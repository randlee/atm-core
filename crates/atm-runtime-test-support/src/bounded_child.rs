/// Runs a child to completion, killing and reaping it if its failure guard expires.
pub fn run_bounded_child(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::ExitStatus> {
    use wait_timeout::ChildExt;
    let mut child = command.spawn()?;
    match child.wait_timeout(timeout) {
        Ok(Some(status)) => Ok(status),
        Ok(None) => {
            child.kill()?;
            child.wait()?;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child exceeded failure guard",
            ))
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}
