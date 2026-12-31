use tokio::process::Command;

const ETXTBSY_MAX_RETRIES: usize = 5;
const ETXTBSY_RETRY_DELAY_MS: u64 = 10;

pub(crate) async fn run_command_with_etxtbsy_retry(
    cmd: &mut Command,
) -> std::io::Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    for attempt in 0..=ETXTBSY_MAX_RETRIES {
        match cmd.output().await {
            Ok(out) => return Ok(out),
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < ETXTBSY_MAX_RETRIES =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(ETXTBSY_RETRY_DELAY_MS)).await;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("retry loop always returns on final attempt")
}
