//! Feature-gated ingress fixture. No external IM client is linked.
#[cfg(not(feature = "feishu"))]
compile_error!("feishu must be gated at the module boundary");

use super::{BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply};
use arbitrate_tools::cancel::CancelSignal;
use std::sync::Mutex;
use tokio::sync::mpsc;

#[derive(Default)]
pub struct FeishuFrontend {
    pending: Mutex<Vec<Inbound>>,
}

impl FeishuFrontend {
    pub fn queue(&self, native: &str, text: impl Into<String>) -> Result<(), FrontendError> {
        let conv = ConvID::new("feishu", native).ok_or("feishu: empty native id")?;
        self.pending.lock().unwrap().push(Inbound {
            conv,
            text: text.into(),
            sender: native.into(),
            event_id: String::new(),
            direct_at: true,
        });
        Ok(())
    }
}

impl Frontend for FeishuFrontend {
    fn name(&self) -> &str {
        "feishu"
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            let pending = std::mem::take(&mut *self.pending.lock().unwrap());
            for item in pending {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Ok(()),
                    sent = inbound.send(item) => sent.map_err(|_| "feishu: inbound closed")?,
                }
            }
            cancel.cancelled().await;
            Ok(())
        })
    }

    fn send<'a>(
        &'a self,
        _: CancelSignal,
        _: &'a ConvID,
        _: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async { Err("feishu: send not implemented".into()) })
    }
}
