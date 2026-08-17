use std::path::PathBuf;
use std::process::Stdio;

pub struct ComposeHandle {
    compose_file: PathBuf,
    stopped: bool,
}

impl ComposeHandle {
    pub async fn up(compose_file: PathBuf) -> anyhow::Result<Self> {
        tracing::info!("docker compose up: {}", compose_file.display());

        let status = tokio::process::Command::new("docker")
            .args([
                "compose",
                "-f",
                compose_file.to_str().unwrap(),
                "up",
                "-d",
            ])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .await?;

        if !status.success() {
            anyhow::bail!("docker compose up failed with {status}");
        }

        Ok(Self {
            compose_file,
            stopped: false,
        })
    }

    pub async fn down(&mut self) -> anyhow::Result<()> {
        if self.stopped {
            return Ok(());
        }
        tracing::info!("docker compose down -v");

        let status = tokio::process::Command::new("docker")
            .args([
                "compose",
                "-f",
                self.compose_file.to_str().unwrap(),
                "down",
                "-v",
            ])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .await?;

        self.stopped = true;
        if !status.success() {
            anyhow::bail!("docker compose down failed with {status}");
        }
        Ok(())
    }
}

impl Drop for ComposeHandle {
    fn drop(&mut self) {
        if !self.stopped {
            // Best-effort synchronous cleanup
            let _ = std::process::Command::new("docker")
                .args([
                    "compose",
                    "-f",
                    self.compose_file.to_str().unwrap(),
                    "down",
                    "-v",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            tracing::info!("docker compose down (drop)");
        }
    }
}
