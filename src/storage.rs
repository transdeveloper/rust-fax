use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FaxStoreEvent {
    Upsert { fax: FaxRecord },
    Deleted { id: Uuid },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FaxDirection {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FaxStatus {
    Queued,
    Dialing,
    Ringing,
    Receiving,
    Sending,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaxRecord {
    pub id: Uuid,
    pub direction: FaxDirection,
    pub status: FaxStatus,
    pub remote_uri: String,
    pub remote_station_id: Option<String>,
    pub pages: usize,
    #[serde(default)]
    pub progress: u8,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub eta_secs: Option<u64>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub pdf_filename: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FaxStore {
    data_dir: PathBuf,
    index_path: PathBuf,
    records: Arc<RwLock<HashMap<Uuid, FaxRecord>>>,
    events_tx: broadcast::Sender<FaxStoreEvent>,
}

impl FaxStore {
    pub fn open(data_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(data_dir.join("inbound"))?;
        std::fs::create_dir_all(data_dir.join("outbound"))?;

        let index_path = data_dir.join("faxes.json");
        let records = if index_path.exists() {
            let raw = std::fs::read_to_string(&index_path)?;
            let list: Vec<FaxRecord> = serde_json::from_str(&raw).unwrap_or_default();
            list.into_iter().map(|r| (r.id, r)).collect()
        } else {
            HashMap::new()
        };

        let (events_tx, _) = broadcast::channel(256);

        Ok(Self {
            data_dir,
            index_path,
            records: Arc::new(RwLock::new(records)),
            events_tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FaxStoreEvent> {
        self.events_tx.subscribe()
    }

    pub fn pdf_path_for(&self, direction: FaxDirection, id: Uuid) -> PathBuf {
        let sub = match direction {
            FaxDirection::Inbound => "inbound",
            FaxDirection::Outbound => "outbound",
        };
        self.data_dir.join(sub).join(format!("{id}.pdf"))
    }

    pub async fn insert(&self, record: FaxRecord) -> anyhow::Result<()> {
        let record_for_event = record.clone();
        {
            let mut guard = self.records.write().await;
            guard.insert(record.id, record);
        }
        self.persist().await?;
        let _ = self.events_tx.send(FaxStoreEvent::Upsert {
            fax: record_for_event,
        });
        Ok(())
    }

    pub async fn update<F>(&self, id: Uuid, f: F) -> anyhow::Result<Option<FaxRecord>>
    where
        F: FnOnce(&mut FaxRecord),
    {
        let updated = {
            let mut guard = self.records.write().await;
            if let Some(rec) = guard.get_mut(&id) {
                f(rec);
                Some(rec.clone())
            } else {
                None
            }
        };
        if let Some(ref rec) = updated {
            self.persist().await?;
            let _ = self
                .events_tx
                .send(FaxStoreEvent::Upsert { fax: rec.clone() });
        }
        Ok(updated)
    }

    pub async fn set_progress(
        &self,
        id: Uuid,
        progress: u8,
        stage: impl Into<String>,
        eta_secs: Option<u64>,
    ) {
        let progress = progress.min(100);
        let stage = stage.into();
        let changed = {
            let mut guard = self.records.write().await;
            if let Some(rec) = guard.get_mut(&id) {
                let next_progress = rec.progress.max(progress);
                if rec.progress != next_progress
                    || rec.stage.as_deref() != Some(stage.as_str())
                    || rec.eta_secs != eta_secs
                {
                    rec.progress = next_progress;
                    rec.stage = Some(stage);
                    rec.eta_secs = eta_secs;
                    Some(rec.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(rec) = changed {
            let _ = self.events_tx.send(FaxStoreEvent::Upsert { fax: rec });
        }
    }

    pub async fn get(&self, id: Uuid) -> Option<FaxRecord> {
        let guard = self.records.read().await;
        guard.get(&id).cloned()
    }

    pub async fn list(&self) -> Vec<FaxRecord> {
        let guard = self.records.read().await;
        let mut items: Vec<FaxRecord> = guard.values().cloned().collect();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        items
    }

    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let removed = {
            let mut guard = self.records.write().await;
            guard.remove(&id)
        };
        if let Some(rec) = removed {
            if let Some(filename) = rec.pdf_filename {
                let sub = match rec.direction {
                    FaxDirection::Inbound => "inbound",
                    FaxDirection::Outbound => "outbound",
                };
                let p = self.data_dir.join(sub).join(filename);
                if p.exists() {
                    let _ = std::fs::remove_file(p);
                }
            }
            self.persist().await?;
            let _ = self.events_tx.send(FaxStoreEvent::Deleted { id });
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn save_pdf(
        &self,
        id: Uuid,
        direction: FaxDirection,
        pdf_bytes: &[u8],
    ) -> anyhow::Result<PathBuf> {
        let path = self.pdf_path_for(direction, id);
        tokio::fs::write(&path, pdf_bytes).await?;
        Ok(path)
    }

    pub async fn read_pdf(&self, id: Uuid) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(rec) = self.get(id).await else {
            return Ok(None);
        };
        let Some(filename) = rec.pdf_filename else {
            return Ok(None);
        };
        let sub = match rec.direction {
            FaxDirection::Inbound => "inbound",
            FaxDirection::Outbound => "outbound",
        };
        let path = self.data_dir.join(sub).join(filename);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = tokio::fs::read(path).await?;
        Ok(Some(bytes))
    }

    async fn persist(&self) -> anyhow::Result<()> {
        let snapshot: Vec<FaxRecord> = {
            let guard = self.records.read().await;
            let mut items: Vec<FaxRecord> = guard.values().cloned().collect();
            items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            items
        };
        let json = serde_json::to_string_pretty(&snapshot)?;
        let tmp_path = self.index_path.with_extension("json.tmp");
        tokio::fs::write(&tmp_path, json).await?;
        tokio::fs::rename(&tmp_path, &self.index_path).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn store_crud_and_pdf_persistence() {
        let dir = std::env::temp_dir().join(format!("rust-fax-store-{}", Uuid::new_v4()));
        let store = FaxStore::open(&dir).unwrap();

        let id = Uuid::new_v4();
        let pdf_data = b"%PDF-1.4\ntest\n%%EOF\n";
        store
            .save_pdf(id, FaxDirection::Inbound, pdf_data)
            .await
            .unwrap();

        let rec = FaxRecord {
            id,
            direction: FaxDirection::Inbound,
            status: FaxStatus::Completed,
            remote_uri: "sip:1001@127.0.0.1".to_string(),
            remote_station_id: Some("TEST-FAX".to_string()),
            pages: 1,
            progress: 100,
            stage: Some("completed".to_string()),
            eta_secs: None,
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            error: None,
            pdf_filename: Some(format!("{id}.pdf")),
        };
        store.insert(rec).await.unwrap();

        let read_back = store.read_pdf(id).await.unwrap().unwrap();
        assert_eq!(read_back, pdf_data);
        assert_eq!(store.list().await.len(), 1);

        // Reopen from disk to verify JSON index persistence
        let store2 = FaxStore::open(&dir).unwrap();
        assert_eq!(store2.list().await.len(), 1);
        assert!(store2.delete(id).await.unwrap());
        assert_eq!(store2.list().await.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn store_emits_only_on_changes() {
        let dir = std::env::temp_dir().join(format!("rust-fax-events-{}", Uuid::new_v4()));
        let store = FaxStore::open(&dir).unwrap();
        let mut rx = store.subscribe();

        let id = Uuid::new_v4();
        let rec = FaxRecord {
            id,
            direction: FaxDirection::Outbound,
            status: FaxStatus::Queued,
            remote_uri: "sip:1002@127.0.0.1".to_string(),
            remote_station_id: None,
            pages: 1,
            progress: 0,
            stage: Some("queued".to_string()),
            eta_secs: None,
            created_at: Utc::now(),
            completed_at: None,
            error: None,
            pdf_filename: None,
        };
        store.insert(rec).await.unwrap();
        assert!(matches!(
            rx.recv().await.unwrap(),
            FaxStoreEvent::Upsert { fax } if fax.id == id && fax.progress == 0
        ));

        // Duplicate progress/stage should not emit an event
        store.set_progress(id, 0, "queued", None).await;
        assert!(rx.try_recv().is_err());

        // Changed progress should emit an event
        store.set_progress(id, 42, "sending page 1", Some(12)).await;
        assert!(matches!(
            rx.recv().await.unwrap(),
            FaxStoreEvent::Upsert { fax } if fax.id == id && fax.progress == 42 && fax.eta_secs == Some(12)
        ));

        // Update should emit an event
        store
            .update(id, |r| {
                r.status = FaxStatus::Completed;
                r.progress = 100;
            })
            .await
            .unwrap();
        assert!(matches!(
            rx.recv().await.unwrap(),
            FaxStoreEvent::Upsert { fax } if fax.id == id && fax.status == FaxStatus::Completed
        ));

        // Delete should emit Deleted
        assert!(store.delete(id).await.unwrap());
        assert!(matches!(
            rx.recv().await.unwrap(),
            FaxStoreEvent::Deleted { id: deleted_id } if deleted_id == id
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
