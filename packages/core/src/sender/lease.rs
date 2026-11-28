//! Exclusive ownership of a physical receiver across sessions and protocols.
use super::{AudioSender, OutputFormat, SenderError};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Clone, Default)]
pub(crate) struct ReceiverLeases(Arc<Mutex<HashMap<String, Weak<()>>>>);

impl ReceiverLeases {
    pub fn wrap(&self, key: String, sender: Box<dyn AudioSender>) -> Box<dyn AudioSender> {
        Box::new(LeasedSender {
            pool: self.clone(),
            key,
            sender,
            lease: None,
        })
    }
}

struct LeasedSender {
    pool: ReceiverLeases,
    key: String,
    sender: Box<dyn AudioSender>,
    lease: Option<Arc<()>>,
}

#[async_trait::async_trait]
impl AudioSender for LeasedSender {
    async fn start(&mut self) -> Result<(), SenderError> {
        if self.lease.is_none() {
            let mut owners = self.pool.0.lock();
            owners.retain(|_, owner| owner.strong_count() > 0);
            if owners.contains_key(&self.key) {
                return Err(SenderError::not_ready("This physical speaker is already in use by another on-air route or transport. Disconnect that route first."));
            }
            let lease = Arc::new(());
            owners.insert(self.key.clone(), Arc::downgrade(&lease));
            self.lease = Some(lease);
        }
        self.sender.start().await
    }

    async fn stop(&mut self) -> Result<(), SenderError> {
        if self.lease.is_some() {
            self.sender.stop().await?;
            self.lease = None;
        }
        Ok(())
    }

    async fn set_volume(&mut self, volume: u8) -> Result<(), SenderError> {
        self.sender.set_volume(volume).await
    }
    fn check_health(&mut self) -> Result<(), SenderError> {
        self.sender.check_health()
    }
    fn name(&self) -> &str {
        self.sender.name()
    }
    fn transport(&self) -> &'static str {
        self.sender.transport()
    }
    fn output_format(&self) -> Option<OutputFormat> {
        self.sender.output_format()
    }
}
