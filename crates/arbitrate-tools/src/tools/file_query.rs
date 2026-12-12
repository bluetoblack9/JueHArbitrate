use std::path::Path;

use crate::cancel::ExecContext;
use crate::permission::{EffectPermit, PreparedTarget};
use crate::registry::ToolError;

pub(super) fn check_cancelled(ctx: &ExecContext) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        return Err(ToolError::Cancelled("tool call cancelled".into()));
    }
    Ok(())
}

pub(super) async fn authorize_read(
    ctx: &ExecContext,
    path: &Path,
) -> Result<(PreparedTarget, EffectPermit), ToolError> {
    check_cancelled(ctx)?;
    let target = ctx.policy().prepare_path(path)?;
    let authorization = ctx.policy().authorize_prepared_read(&target);
    let permit = if let Some(cancel) = ctx.cancel() {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ToolError::Cancelled("waiting for read permission".into())),
            result = authorization => result?,
        }
    } else {
        authorization.await?
    };
    check_cancelled(ctx)?;
    Ok((target, permit))
}
