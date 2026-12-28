use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd as PipeHandle;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle as PipeHandle;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::limits::MAX_DIAGNOSTIC_BYTES;

#[cfg(unix)]
static INTERRUPT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
#[allow(unsafe_code)]
pub fn install_interrupt_handler() -> std::io::Result<()> {
    extern "C" fn interrupt(signal: libc::c_int) {
        // Only a lock-free atomic store is safe here. Each supervisor owns
        // termination and reaping of its own still-live process group.
        INTERRUPT.store(signal, std::sync::atomic::Ordering::Relaxed);
    }

    // SAFETY: the controller installs this process-lifetime handler before
    // starting threads. The function has the signal handler ABI and no borrowed state.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = interrupt as *const () as libc::sighandler_t;
        if libc::sigemptyset(&mut action.sa_mask) != 0
            || [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT]
                .into_iter()
                .any(|signal| libc::sigaction(signal, &action, std::ptr::null_mut()) != 0)
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn interrupted() -> bool {
    interrupt_status().is_some()
}

pub fn interrupt_status() -> Option<i32> {
    #[cfg(unix)]
    {
        let signal = INTERRUPT.load(std::sync::atomic::Ordering::Relaxed);
        (signal != 0).then_some(128 + signal)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[derive(Debug)]
pub struct ProcessOutput {
    pub status: Option<ExitStatus>,
    pub timed_out: bool,
    pub stdout: Capture,
    pub stderr: Capture,
}

#[derive(Debug, Default)]
pub struct Capture {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

pub fn run(mut command: Command, deadline: Instant) -> std::io::Result<ProcessOutput> {
    let mut output = ProcessOutput {
        status: None,
        timed_out: false,
        stdout: Capture::default(),
        stderr: Capture::default(),
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    if interrupted() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if Instant::now() >= deadline {
        output.timed_out = true;
        return Ok(output);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut stop = deadline;
    loop {
        if interrupted() || Instant::now() >= stop {
            output.timed_out = !interrupted() && stop == deadline;
            if output.status.is_none() {
                terminate(&mut child);
                output.status = child.wait().ok();
            }
            output.stdout.truncated |= stdout.is_some();
            output.stderr.truncated |= stderr.is_some();
            break;
        }
        // Read at most one chunk per pipe before checking the clock and child
        // again. A descendant retaining a pipe cannot strand a reader thread.
        let progress =
            drain(&mut stdout, &mut output.stdout) | drain(&mut stderr, &mut output.stderr);
        if output.status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    output.status = Some(status);
                    stop = deadline.min(Instant::now() + Duration::from_secs(1));
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
        if output.status.is_some() && stdout.is_none() && stderr.is_none() {
            break;
        }
        if !progress {
            thread::sleep(
                Duration::from_millis(5).min(stop.saturating_duration_since(Instant::now())),
            );
        }
    }
    Ok(output)
}

fn terminate(child: &mut std::process::Child) {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    if let Ok(pid) = i32::try_from(child.id())
        && pid > 1
    {
        // SAFETY: this unreaped child leads the private group created above.
        // Never address the controller's group or signal a reaped child's ID.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

fn drain(pipe: &mut Option<impl Read + PipeHandle>, capture: &mut Capture) -> bool {
    let Some(reader) = pipe else { return false };
    let mut buffer = [0; 8192];
    let read = match readable(reader) {
        Ok(false) => return false,
        Ok(true) => reader.read(&mut buffer),
        Err(error) => Err(error),
    };
    match read {
        Ok(0) => *pipe = None,
        Ok(length) => {
            let keep = length.min(MAX_DIAGNOSTIC_BYTES - capture.bytes.len());
            capture.bytes.extend_from_slice(&buffer[..keep]);
            capture.truncated |= keep < length;
        }
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return false,
        Err(_) => {
            capture.truncated = true;
            *pipe = None;
        }
    }
    true
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn readable(pipe: &impl PipeHandle) -> std::io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd is a single writable pollfd and the borrowed pipe stays open.
    // The supervisor is its only reader. Hangup also permits a read for EOF.
    match unsafe { libc::poll(&mut fd, 1, 0) } {
        -1 => Err(std::io::Error::last_os_error()),
        count => Ok(count != 0),
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn readable(pipe: &impl PipeHandle) -> std::io::Result<bool> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut available = 0;
    // SAFETY: the pipe stays open for this call. No data buffer is requested
    // and available points to a live DWORD. Only this supervisor reads it.
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } != 0
    {
        return Ok(available != 0);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
        return Ok(true); // Rust maps the subsequent broken-pipe read to EOF.
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn bounded_capture_drains_and_marks_truncation() {
        #[cfg(unix)]
        let command = {
            let mut command = Command::new("sh");
            command.args(["-c", "i=0; while [ $i -lt 5000 ]; do echo 1234567890123456; echo 1234567890123456 >&2; i=$((i+1)); done"]);
            command
        };
        #[cfg(windows)]
        let command = {
            use std::os::windows::process::CommandExt;
            let mut command = Command::new("cmd");
            command.raw_arg("/D /Q /C for /L %i in (1,1,5000) do (echo 1234567890123456 & echo 1234567890123456 1>&2)");
            command
        };
        let output = run(command, Instant::now() + Duration::from_secs(10)).unwrap();
        assert!(!output.timed_out);
        for captured in [output.stdout, output.stderr] {
            assert_eq!(captured.bytes.len(), MAX_DIAGNOSTIC_BYTES);
            assert!(captured.truncated);
        }
    }

    #[test]
    fn expired_deadline_never_spawns() {
        let output = run(Command::new("missing-imglean-test-command"), Instant::now()).unwrap();
        assert!(output.timed_out);
        assert!(output.status.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_stops_descendants_in_the_worker_group() {
        let mut artifacts = crate::artifacts::Artifacts::temporary().unwrap();
        let marker = artifacts.reserve_path("late-write").unwrap();
        let mut command = Command::new("sh");
        command.env("MARKER", &marker).args([
            "-c",
            r#"(sleep 0.5; echo late >> "$MARKER") & echo ready; wait"#,
        ]);
        let output = run(command, Instant::now() + Duration::from_millis(250)).unwrap();
        assert_eq!(output.stdout.bytes.trim_ascii_end(), b"ready");
        assert!(output.timed_out);
        thread::sleep(Duration::from_millis(400));
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn inherited_pipes_share_the_remaining_deadline() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 2 & exit 0"]);
        let start = Instant::now();
        let output = run(command, start + Duration::from_millis(150)).unwrap();
        assert!(output.timed_out);
        assert!(output.stdout.truncated && output.stderr.truncated);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn captures_a_successful_process() {
        let command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "echo output"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "printf output"]);
            command
        };
        let output = run(command, Instant::now() + Duration::from_secs(2)).unwrap();
        assert!(output.status.is_some_and(|status| status.success()));
        assert_eq!(output.stdout.bytes.trim_ascii_end(), b"output");
    }

    #[test]
    fn terminates_a_process_at_the_deadline() {
        let command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "ping -n 6 127.0.0.1 >nul"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "sleep 5"]);
            command
        };
        #[cfg(unix)]
        let mut command = command;
        #[cfg(unix)]
        command.env_clear().env("PATH", "/usr/bin:/bin");
        let started = Instant::now();
        let output = run(command, Instant::now() + Duration::from_millis(10)).unwrap();
        assert!(output.timed_out);
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
