use crate::config::Config;
use crate::fax::{FaxPage, ProgressTx, ProgressUpdate};
use crate::fax::rtp::{AudioReceiveOutcome, AudioSendOutcome, receive_fax_audio, send_fax_audio};
use crate::fax::t30::{receive_fax, send_fax};
use crate::pdf::pages_to_pdf;
use crate::sip::{FaxMediaMode, IncomingCall, SipUa, SipUaStatus};
use crate::storage::{FaxDirection, FaxRecord, FaxStatus, FaxStore};
use chrono::Utc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{error, info};
use uuid::Uuid;

#[derive(Clone)]
pub struct FaxService {
    pub config: Config,
    pub store: FaxStore,
    pub sip_ua: Arc<SipUa>,
}

impl FaxService {
    pub async fn start(config: Config) -> anyhow::Result<Arc<Self>> {
        let store = FaxStore::open(&config.storage.data_dir)?;
        let (sip_ua, incoming_rx) = SipUa::start(config.sip.clone(), config.fax.clone()).await?;

        let service = Arc::new(Self {
            config,
            store,
            sip_ua,
        });

        let svc_clone = Arc::clone(&service);
        tokio::spawn(async move {
            svc_clone.incoming_loop(incoming_rx).await;
        });

        Ok(service)
    }

    pub async fn sip_status(&self) -> SipUaStatus {
        self.sip_ua.status().await
    }

    pub fn trigger_reregister(&self) {
        self.sip_ua.trigger_reregister();
    }

    async fn incoming_loop(self: Arc<Self>, mut incoming_rx: mpsc::UnboundedReceiver<IncomingCall>) {
        while let Some(call) = incoming_rx.recv().await {
            let svc = Arc::clone(&self);
            tokio::spawn(async move {
                svc.handle_incoming_call(call).await;
            });
        }
    }

    fn spawn_progress_tracker(&self, id: Uuid) -> ProgressTx {
        let (tx, mut rx) = mpsc::unbounded_channel::<ProgressUpdate>();
        let store = self.store.clone();
        tokio::spawn(async move {
            while let Some(upd) = rx.recv().await {
                store
                    .set_progress(id, upd.percent, upd.stage, upd.eta_secs)
                    .await;
            }
        });
        ProgressTx::new(tx)
    }

    async fn handle_incoming_call(self: Arc<Self>, call: IncomingCall) {
        let id = Uuid::new_v4();
        let record = FaxRecord {
            id,
            direction: FaxDirection::Inbound,
            status: FaxStatus::Receiving,
            remote_uri: call.remote_uri.clone(),
            remote_station_id: None,
            pages: 0,
            progress: 5,
            stage: Some("answering".to_string()),
            eta_secs: None,
            created_at: Utc::now(),
            completed_at: None,
            error: None,
            pdf_filename: None,
        };
        if let Err(e) = self.store.insert(record).await {
            error!("Failed to insert inbound fax record {id}: {e}");
        }

        let progress = self.spawn_progress_tracker(id);
        let timeout = Duration::from_secs(self.config.fax.session_timeout_secs);
        let res = match call.media_mode {
            FaxMediaMode::T38 => {
                receive_fax(
                    call.udptl_socket,
                    call.remote_udptl_rx,
                    &self.config.fax.station_id,
                    self.config.fax.udptl_redundancy,
                    timeout,
                    call.bye_rx,
                    progress.clone(),
                )
                .await
            }
            FaxMediaMode::Audio => {
                match receive_fax_audio(
                    Arc::clone(&call.udptl_socket),
                    call.remote_udptl_rx.clone(),
                    call.peer_sip_ip,
                    call.mode_rx,
                    call.audio_pt,
                    &self.config.fax.station_id,
                    timeout,
                    call.bye_rx.clone(),
                    progress.clone(),
                )
                .await
                {
                    Ok(AudioReceiveOutcome::Received(fax)) => Ok(fax),
                    Ok(AudioReceiveOutcome::SwitchedToT38) => {
                        info!("Inbound call {} switched from G.711 audio to T.38 UDPTL", call.call_id);
                        receive_fax(
                            call.udptl_socket,
                            call.remote_udptl_rx,
                            &self.config.fax.station_id,
                            self.config.fax.udptl_redundancy,
                            timeout,
                            call.bye_rx,
                            progress.clone(),
                        )
                        .await
                    }
                    Err(e) => Err(e),
                }
            }
        };

        let _ = call.sip_ua.send_bye(&call.call_id).await;

        match res {
            Ok(received) => {
                let page_count = received.pages.len();
                match pages_to_pdf(&received.pages) {
                    Ok(pdf_bytes) => {
                        if let Err(e) = self
                            .store
                            .save_pdf(id, FaxDirection::Inbound, &pdf_bytes)
                            .await
                        {
                            error!("Failed to save inbound PDF {id}: {e}");
                            let _ = self
                                .store
                                .update(id, |r| {
                                    r.status = FaxStatus::Failed;
                                    r.eta_secs = None;
                                    r.error = Some(format!("failed to save PDF: {e}"));
                                    r.completed_at = Some(Utc::now());
                                })
                                .await;
                            return;
                        }
                        let filename = format!("{id}.pdf");
                        let _ = self
                            .store
                            .update(id, |r| {
                                r.status = FaxStatus::Completed;
                                r.progress = 100;
                                r.stage = Some("completed".to_string());
                                r.eta_secs = None;
                                r.pages = page_count;
                                r.remote_station_id = received.remote_station_id;
                                r.pdf_filename = Some(filename);
                                r.completed_at = Some(Utc::now());
                            })
                            .await;
                        info!("Saved inbound fax {id} ({page_count} pages) as PDF");
                    }
                    Err(e) => {
                        let _ = self
                            .store
                            .update(id, |r| {
                                r.status = FaxStatus::Failed;
                                r.eta_secs = None;
                                r.error = Some(format!("PDF generation failed: {e}"));
                                r.completed_at = Some(Utc::now());
                            })
                            .await;
                    }
                }
            }
            Err(e) => {
                error!("Inbound fax {id} failed: {e}");
                let _ = self
                    .store
                    .update(id, |r| {
                        r.status = FaxStatus::Failed;
                        r.eta_secs = None;
                        r.error = Some(e.to_string());
                        r.completed_at = Some(Utc::now());
                    })
                    .await;
            }
        }
    }

    /// Queue and send an outbound fax asynchronously, returning the `FaxRecord` immediately.
    pub async fn send_fax_async(
        self: &Arc<Self>,
        target: String,
        pages: Vec<FaxPage>,
    ) -> anyhow::Result<FaxRecord> {
        let id = Uuid::new_v4();
        let page_count = pages.len();
        let pdf_bytes = pages_to_pdf(&pages)?;
        self.store
            .save_pdf(id, FaxDirection::Outbound, &pdf_bytes)
            .await?;

        let record = FaxRecord {
            id,
            direction: FaxDirection::Outbound,
            status: FaxStatus::Queued,
            remote_uri: target.clone(),
            remote_station_id: None,
            pages: page_count,
            progress: 0,
            stage: Some("queued".to_string()),
            eta_secs: None,
            created_at: Utc::now(),
            completed_at: None,
            error: None,
            pdf_filename: Some(format!("{id}.pdf")),
        };
        self.store.insert(record.clone()).await?;

        let svc = Arc::clone(self);
        tokio::spawn(async move {
            svc.execute_outbound(id, target, pages).await;
        });

        Ok(record)
    }

    async fn execute_outbound(self: Arc<Self>, id: Uuid, target: String, pages: Vec<FaxPage>) {
        let _ = self
            .store
            .update(id, |r| {
                r.status = FaxStatus::Dialing;
                r.progress = 5;
                r.stage = Some("dialing".to_string());
            })
            .await;

        let call = match self.sip_ua.dial(&target).await {
            Ok(c) => c,
            Err(e) => {
                error!("Outbound fax {id} dial failed: {e}");
                let _ = self
                    .store
                    .update(id, |r| {
                        r.status = FaxStatus::Failed;
                        r.stage = Some("failed".to_string());
                        r.eta_secs = None;
                        r.error = Some(e.to_string());
                        r.completed_at = Some(Utc::now());
                    })
                    .await;
                return;
            }
        };

        let _ = self
            .store
            .update(id, |r| {
                r.status = FaxStatus::Sending;
                r.progress = 10;
                r.stage = Some("connected".to_string());
                r.remote_uri = call.remote_uri.clone();
            })
            .await;

        let progress = self.spawn_progress_tracker(id);
        let timeout = Duration::from_secs(self.config.fax.session_timeout_secs);
        let res = match call.media_mode {
            FaxMediaMode::T38 => {
                send_fax(
                    Arc::clone(&call.udptl_socket),
                    call.remote_udptl,
                    &self.config.fax.station_id,
                    &pages,
                    self.config.fax.udptl_redundancy,
                    timeout,
                    call.bye_rx.clone(),
                    progress.clone(),
                )
                .await
            }
            FaxMediaMode::Audio => {
                match send_fax_audio(
                    Arc::clone(&call.udptl_socket),
                    call.remote_udptl,
                    call.peer_sip_ip,
                    call.mode_rx.clone(),
                    call.audio_pt,
                    &self.config.fax.station_id,
                    &pages,
                    timeout,
                    call.bye_rx.clone(),
                    progress.clone(),
                )
                .await
                {
                    Ok(AudioSendOutcome::Sent(s)) => Ok(s),
                    Ok(AudioSendOutcome::SwitchedToT38) => {
                        let t38_addr = (*call.remote_udptl_rx.borrow()).unwrap_or(call.remote_udptl);
                        info!("Outbound call {} switched from G.711 audio to T.38 UDPTL ({t38_addr})", call.call_id);
                        send_fax(
                            Arc::clone(&call.udptl_socket),
                            t38_addr,
                            &self.config.fax.station_id,
                            &pages,
                            self.config.fax.udptl_redundancy,
                            timeout,
                            call.bye_rx.clone(),
                            progress.clone(),
                        )
                        .await
                    }
                    Err(e) => Err(e),
                }
            }
        };

        call.hangup().await;

        match res {
            Ok(send_res) => {
                let _ = self
                    .store
                    .update(id, |r| {
                        r.status = FaxStatus::Completed;
                        r.progress = 100;
                        r.stage = Some("completed".to_string());
                        r.eta_secs = None;
                        r.remote_station_id = send_res.remote_station_id;
                        r.completed_at = Some(Utc::now());
                    })
                    .await;
                info!("Outbound fax {id} completed ({} pages)", send_res.pages_sent);
            }
            Err(e) => {
                error!("Outbound fax {id} failed: {e}");
                let _ = self
                    .store
                    .update(id, |r| {
                        r.status = FaxStatus::Failed;
                        r.eta_secs = None;
                        r.error = Some(e.to_string());
                        r.completed_at = Some(Utc::now());
                    })
                    .await;
            }
        }
    }
}
