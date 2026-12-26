use std::time::Duration;

use async_trait::async_trait;
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::{CommandBackend, CommandOutput};
use tokio::process::Command;

/// Cross-platform subprocess implementation of `CommandBackend`.
#[derive(Debug, Default)]
pub struct SubprocessCommandBackend;

#[async_trait]
impl CommandBackend for SubprocessCommandBackend {
    async fn run_preset(
        &self,
        program: &str,
        args: &[String],
        timeout_secs: u32,
    ) -> CoreResult<CommandOutput> {
        let fut = Command::new(program).args(args).output();
        let output = tokio::time::timeout(Duration::from_secs(timeout_secs as u64), fut)
            .await
            .map_err(|_| CoreError::OsBackend(format!("Command timed out after {timeout_secs}s")))??;

        Ok(CommandOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    async fn run_oneshot(&self, command: &str, timeout_secs: u32) -> CoreResult<CommandOutput> {
        #[cfg(target_os = "windows")]
        let fut = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", command])
            .output();

        #[cfg(not(target_os = "windows"))]
        let fut = Command::new("/bin/bash").args(["-c", command]).output();

        let output = tokio::time::timeout(Duration::from_secs(timeout_secs as u64), fut)
            .await
            .map_err(|_| CoreError::OsBackend(format!("Command timed out after {timeout_secs}s")))??;

        Ok(CommandOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_oneshot_echo() {
        let backend = SubprocessCommandBackend;
        let out = backend.run_oneshot("echo hello_phone_connect", 5).await.unwrap();
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.trim().contains("hello_phone_connect"));
    }
}
