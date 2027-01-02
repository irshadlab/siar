//! Backup and restore for the window (ui-ux-16), over the daemon's admin
//! commands. The passphrase is configured on the daemon and never passes
//! through here.

use std::future::Future;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use siar_runtime::ipc::IpcClient;
use siar_runtime::protocol::{Command, Role};
use siar_runtime::CommandId;

async fn admin(socket: &Path) -> Result<IpcClient, String> {
    let client = IpcClient::connect_local(socket, Role::Admin, "window-backup")
        .await
        .map_err(|e| format!("Couldn’t reach the Siar service: {e}"))?;
    if client.role < Role::Admin {
        return Err("This user isn’t allowed to manage backups.".to_owned());
    }
    Ok(client)
}

async fn send(client: &mut IpcClient, command: Command) -> Result<(), String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // A fresh id per intent, so a repeat click is a new request.
    client
        .command(
            CommandId(nanos << 16 | u128::from(std::process::id())),
            command,
        )
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

fn folder_of(folder: &str) -> Result<String, String> {
    let folder = folder.trim();
    if !Path::new(folder).is_absolute() {
        return Err("Enter a full folder path, such as /home/you/siar-backups.".to_owned());
    }
    Ok(folder.to_owned())
}

/// Write an encrypted backup into `folder`.
pub async fn create_backup(socket: &Path, folder: &str) -> Result<String, String> {
    let target = folder_of(folder)?;
    let mut client = admin(socket).await?;
    send(&mut client, Command::CreateBackup { target })
        .await
        .map_err(|e| format!("Backup failed: {e}"))?;
    Ok("Backup written.".to_owned())
}

/// Stage the newest backup in `folder`, then restart the service to apply it.
/// The current data is moved aside by the daemon, not deleted.
pub async fn restore_backup<S, Fut>(socket: &Path, folder: &str, start: S) -> Result<String, String>
where
    S: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let source = folder_of(folder)?;
    let mut client = admin(socket).await?;
    send(&mut client, Command::SetMaintenance(true))
        .await
        .map_err(|e| format!("Couldn’t pause the service: {e}"))?;
    if let Err(e) = send(&mut client, Command::RestoreBackup { source }).await {
        if let Err(resume) = send(&mut client, Command::SetMaintenance(false)).await {
            tracing::warn!(error = %resume, "couldn't leave maintenance");
        }
        return Err(format!("Restore failed, nothing changed: {e}"));
    }
    drop(client);
    crate::restart_daemon(socket, start)
        .await
        .map_err(|e| format!("Restore is staged. Restart the Siar service to apply it. ({e})"))?;
    Ok("Backup restored.".to_owned())
}
