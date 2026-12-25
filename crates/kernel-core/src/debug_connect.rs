//! Waiting for the debugged kernel to connect back to the supervisor.

use serde_json::Value;
use std::{collections::VecDeque, future::Future, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{sleep, timeout},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
// Adapters report the exit code and the kernel's last output around `terminated`.
const REPORT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REPORTED_OUTPUT: usize = 4096;

/// Wait for the kernel while collecting the adapter's events into `events`,
/// which the caller replays once connected. The error names the kernel's exit
/// code and console output when the adapter reported them.
///
/// A debugger pauses on an unhandled exception, which would leave a crashed
/// kernel waiting out the timeout with nothing printed. `resume` lets the paused
/// thread go so the kernel reports the exception and exits. It runs on its own
/// task, so a slow reply can't hold up the accept or the deadline.
///
/// `events` may already hold what the adapter sent before the wait began; those
/// are handled first, so a kernel that has already exited is reported at once.
pub(crate) async fn wait_for_kernel<F: Future<Output = ()> + Send + 'static>(
    language: &str,
    listener: &TcpListener,
    token: &[u8; 32],
    dap_events: &mut mpsc::UnboundedReceiver<Value>,
    events: &mut Vec<Value>,
    mut resume: impl FnMut(i64) -> F,
) -> Result<TcpStream, String> {
    // Pinned outside the loop: the adapter reports every module and thread the
    // kernel loads while it connects, and none of those may restart the accept.
    let accept = crate::accept_kernel(listener, token);
    let deadline = sleep(CONNECT_TIMEOUT);
    tokio::pin!(accept, deadline);
    let mut exception = None;
    let mut buffered: VecDeque<Value> = std::mem::take(events).into();
    let failure = loop {
        let message = match buffered.pop_front() {
            Some(message) => message,
            None => tokio::select! {
                biased;
                accepted = &mut accept => {
                    return accepted.map_err(|error| {
                        format!("Could not accept debug kernel connection: {error}")
                    });
                }
                message = dap_events.recv() => match message {
                    Some(message) => message,
                    None => break format!("Debug adapter exited before the {language} kernel connected"),
                },
                _ = &mut deadline => break format!("Timed out waiting for the {language} debug kernel to connect"),
            },
        };
        if message["event"] == "stopped" && message["body"]["reason"] == "exception" {
            // Not replayed: the pause is over once resumed.
            exception = message["body"]["text"].as_str().map(str::to_owned);
            if let Some(thread) = message["body"]["threadId"].as_i64() {
                tokio::spawn(resume(thread));
            }
            continue;
        }
        let ended = matches!(message["event"].as_str(), Some("terminated" | "exited"));
        events.push(message);
        if ended {
            break format!("{language} debug kernel exited before connecting");
        }
    };
    let _ = timeout(REPORT_TIMEOUT, async {
        while !(reported(events, "exited") && reported(events, "terminated")) {
            match dap_events.recv().await {
                Some(message) => events.push(message),
                None => break,
            }
        }
    })
    .await;
    Err(describe_failure(&failure, events, exception.as_deref()))
}

fn reported(events: &[Value], name: &str) -> bool {
    events.iter().any(|message| message["event"] == name)
}

/// `exception` is the debugger's own description, for a kernel that printed nothing.
fn describe_failure(failure: &str, events: &[Value], exception: Option<&str>) -> String {
    let exit_code = events
        .iter()
        .find(|message| message["event"] == "exited")
        .and_then(|message| message["body"]["exitCode"].as_i64())
        .map(|code| format!(" (exit code {code})"))
        .unwrap_or_default();
    let output: String = events
        .iter()
        .filter(|message| message["event"] == "output")
        .filter(|message| message["body"]["category"] != "telemetry")
        .filter_map(|message| message["body"]["output"].as_str())
        .collect();
    let output = match output.trim() {
        "" => exception.unwrap_or_default(),
        output => output,
    };
    // Keep the start: .NET names an unhandled exception before its stack trace.
    let mut end = output.len().min(MAX_REPORTED_OUTPUT);
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    let separator = if output.is_empty() { "" } else { "\n" };
    format!("{failure}{exit_code}.{separator}{}", &output[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TOKEN: [u8; 32] = [7; 32];

    async fn listen() -> (TcpListener, std::net::SocketAddr) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    async fn wait(
        listener: &TcpListener,
        dap_events: &mut mpsc::UnboundedReceiver<Value>,
    ) -> Result<TcpStream, String> {
        let mut events = Vec::new();
        wait_for_kernel("C#", listener, &TOKEN, dap_events, &mut events, |_| async {
        })
        .await
    }

    /// The host's end must be the kernel's own connection, still open.
    async fn assert_connected(stream: Result<TcpStream, String>, kernel: &mut TcpStream) {
        let mut stream = stream.expect("kernel was not accepted");
        kernel.write_all(b"ok").await.unwrap();
        let mut received = [0; 2];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"ok");
    }

    #[tokio::test]
    async fn adapter_events_during_the_handshake_do_not_drop_the_kernel() {
        let (listener, address) = listen().await;
        let (events, mut dap_events) = mpsc::unbounded_channel();
        let kernel = async {
            let mut kernel = TcpStream::connect(address).await.unwrap();
            for part in TOKEN.chunks(8) {
                sleep(Duration::from_millis(20)).await;
                events.send(json!({"event": "module"})).unwrap();
                sleep(Duration::from_millis(20)).await;
                kernel.write_all(part).await.unwrap();
            }
            kernel
        };
        let (stream, mut kernel) = tokio::join!(wait(&listener, &mut dap_events), kernel);
        assert_connected(stream, &mut kernel).await;
    }

    #[tokio::test]
    async fn a_slow_kernel_is_accepted_past_silent_and_wrong_strangers() {
        let (listener, address) = listen().await;
        let (_events, mut dap_events) = mpsc::unbounded_channel();
        let kernel = async {
            let silent = TcpStream::connect(address).await.unwrap();
            let mut wrong = TcpStream::connect(address).await.unwrap();
            wrong.write_all(&[0; 32]).await.unwrap();
            let mut kernel = TcpStream::connect(address).await.unwrap();
            // Longer than the 250 ms a token was once allowed to take.
            sleep(Duration::from_millis(600)).await;
            kernel.write_all(&TOKEN).await.unwrap();
            (kernel, silent, wrong)
        };
        let (stream, (mut kernel, _silent, _wrong)) =
            tokio::join!(wait(&listener, &mut dap_events), kernel);
        assert_connected(stream, &mut kernel).await;
    }

    #[tokio::test]
    async fn an_early_exit_reports_the_exit_code_and_kernel_output() {
        let (listener, _) = listen().await;
        let (events, mut dap_events) = mpsc::unbounded_channel();
        for message in [
            json!({"event": "output", "body": {"category": "stderr", "output": "Unhandled exception. "}}),
            json!({"event": "terminated"}),
            json!({"event": "output", "body": {"category": "stderr", "output": "No route to host\n"}}),
            json!({"event": "exited", "body": {"exitCode": 134}}),
        ] {
            events.send(message).unwrap();
        }
        assert_eq!(
            wait(&listener, &mut dap_events).await.unwrap_err(),
            "C# debug kernel exited before connecting (exit code 134).\n\
             Unhandled exception. No route to host"
        );
    }

    #[tokio::test]
    async fn a_silent_stranger_is_closed_after_the_handshake_limit() {
        let (listener, address) = listen().await;
        let accept = crate::accept_kernel_within(&listener, &TOKEN, Duration::from_millis(100));
        tokio::pin!(accept);
        let mut silent = TcpStream::connect(address).await.unwrap();
        let mut byte = [0; 1];
        let read = tokio::select! {
            _ = &mut accept => panic!("a stranger was accepted"),
            read = timeout(Duration::from_secs(5), silent.read(&mut byte)) => read,
        };
        assert!(
            matches!(read, Ok(Ok(0)) | Ok(Err(_))),
            "the silent connection was left open: {read:?}"
        );
    }

    #[tokio::test]
    async fn an_exit_buffered_before_the_wait_is_reported_at_once() {
        let (listener, _) = listen().await;
        let (_events, mut dap_events) = mpsc::unbounded_channel();
        let mut buffered = vec![
            json!({"event": "exited", "body": {"exitCode": 3}}),
            json!({"event": "terminated"}),
        ];
        let waited = timeout(
            Duration::from_secs(5),
            wait_for_kernel(
                "C#",
                &listener,
                &TOKEN,
                &mut dap_events,
                &mut buffered,
                |_| async {},
            ),
        )
        .await
        .expect("waited for a kernel that had already exited");
        assert_eq!(
            waited.unwrap_err(),
            "C# debug kernel exited before connecting (exit code 3)."
        );
    }

    #[tokio::test]
    async fn a_slow_resume_does_not_hold_up_the_kernel() {
        let (listener, address) = listen().await;
        let (events, mut dap_events) = mpsc::unbounded_channel();
        events
            .send(json!({"event": "stopped", "body": {"reason": "exception", "threadId": 1}}))
            .unwrap();
        let mut replayed = Vec::new();
        let kernel = async {
            sleep(Duration::from_millis(50)).await;
            let mut kernel = TcpStream::connect(address).await.unwrap();
            kernel.write_all(&TOKEN).await.unwrap();
            kernel
        };
        let (stream, mut kernel) = tokio::join!(
            timeout(
                Duration::from_secs(5),
                wait_for_kernel(
                    "C#",
                    &listener,
                    &TOKEN,
                    &mut dap_events,
                    &mut replayed,
                    |_| { std::future::pending::<()>() }
                ),
            ),
            kernel,
        );
        assert_connected(stream.expect("the resume held up the kernel"), &mut kernel).await;
    }

    #[tokio::test]
    async fn an_exception_pause_is_resumed_so_the_crash_is_reported() {
        let (listener, _) = listen().await;
        let (events, mut dap_events) = mpsc::unbounded_channel();
        events
            .send(json!({"event": "stopped", "body": {
                "reason": "exception", "threadId": 5, "text": "An InvalidOperationException"
            }}))
            .unwrap();
        let mut replayed = Vec::new();
        let error = wait_for_kernel(
            "C#",
            &listener,
            &TOKEN,
            &mut dap_events,
            &mut replayed,
            |thread| {
                assert_eq!(thread, 5);
                events
                    .send(json!({"event": "exited", "body": {"exitCode": 1}}))
                    .unwrap();
                events.send(json!({"event": "terminated"})).unwrap();
                async {}
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            "C# debug kernel exited before connecting (exit code 1).\nAn InvalidOperationException"
        );
        assert!(!reported(&replayed, "stopped"));
    }
}
