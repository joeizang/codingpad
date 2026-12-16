use codingpad_kernel_core::{resolve_netcoredbg, DebugEvent, KernelEvent, Language, Supervisor};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

fn skip_without_netcoredbg(test_name: &str) -> bool {
    match resolve_netcoredbg(None) {
        Ok(_) => false,
        Err(reason) => {
            eprintln!("SKIPPING {test_name}: {reason}");
            true
        }
    }
}

#[tokio::test]
async fn csharp_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints() {
    if skip_without_netcoredbg(
        "csharp_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints",
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("two_breakpoints.cs");
    let source = concat!(
        "var a = 10;\n",
        "var b = a + 5;\n",
        "Console.WriteLine($\"mid:{b}\");\n",
        "var c = b * 2;\n",
        "c.Dump();\n",
    );
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();

    let supervisor = Arc::new(Supervisor::default());

    // Run twice under the debugger to confirm breakpoints bind for each run's
    // newly compiled in-memory assembly.
    for iteration in 1..=2 {
        let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
        let sup = Arc::clone(&supervisor);
        let path_clone = script_path_str.clone();
        let handle = tokio::spawn(async move {
            sup.debug_language_at_with_data(
                "dbg-two",
                source,
                Language::Csharp,
                Some(&path_clone),
                &[2, 4],
                None,
                move |event| {
                    let _ = tx.send(event);
                },
            )
            .await
        });

        let mut stdout = String::new();
        let mut dumped_values = Vec::new();
        let mut paused_lines = Vec::new();

        // Wait for first pause at line 2.
        timeout(Duration::from_secs(30), async {
            while let Some(event) = rx.recv().await {
                match event {
                    DebugEvent::Kernel {
                        event: KernelEvent { method, params },
                    } => {
                        if method == "stream" && params["stream"] == "stdout" {
                            if let Some(text) = params["text"].as_str() {
                                stdout.push_str(text);
                            }
                        } else if method == "dump" {
                            dumped_values.push(params["node"]["v"].clone());
                        }
                    }
                    DebugEvent::Paused { line, .. } => {
                        paused_lines.push(line);
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("Timed out waiting for first breakpoint");

        assert_eq!(
            paused_lines,
            vec![Some(2)],
            "iteration {iteration}: expected pause on line 2"
        );
        assert!(
            !stdout.contains("mid:15"),
            "iteration {iteration}: line 3 must not have run before continuing from line 2"
        );

        supervisor
            .debug_continue("dbg-two", None)
            .await
            .expect("continue from first breakpoint failed");

        // Wait for second pause at line 4.
        timeout(Duration::from_secs(30), async {
            while let Some(event) = rx.recv().await {
                match event {
                    DebugEvent::Kernel {
                        event: KernelEvent { method, params },
                    } => {
                        if method == "stream" && params["stream"] == "stdout" {
                            if let Some(text) = params["text"].as_str() {
                                stdout.push_str(text);
                            }
                        } else if method == "dump" {
                            dumped_values.push(params["node"]["v"].clone());
                        }
                    }
                    DebugEvent::Paused { line, .. } => {
                        paused_lines.push(line);
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("Timed out waiting for second breakpoint");

        assert_eq!(
            paused_lines,
            vec![Some(2), Some(4)],
            "iteration {iteration}: expected pause on line 4"
        );
        assert!(
            stdout.contains("mid:15"),
            "iteration {iteration}: expected stdout from line 3 before pausing on line 4, got {stdout:?}"
        );

        supervisor
            .debug_continue("dbg-two", None)
            .await
            .expect("continue from second breakpoint failed");

        let result = timeout(Duration::from_secs(30), handle)
            .await
            .expect("Timed out waiting for debug run to finish")
            .expect("debug task panicked")
            .expect("debug run returned error");

        while let Ok(event) = rx.try_recv() {
            if let DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } = event
            {
                if method == "dump" {
                    dumped_values.push(params["node"]["v"].clone());
                }
            }
        }

        assert!(result.ok, "iteration {iteration}: expected ok debug run");
        assert!(!result.stopped);
        assert_eq!(
            dumped_values,
            vec![serde_json::json!(30)],
            "iteration {iteration}: expected final dump of 30"
        );
    }

    // Normal Run on the same script ignores breakpoints and finishes directly.
    let mut run_events = Vec::new();
    let normal = timeout(
        Duration::from_secs(30),
        supervisor.run_language_at(
            "dbg-two",
            source,
            Language::Csharp,
            Some(&script_path_str),
            |event| run_events.push(event),
        ),
    )
    .await
    .expect("Normal run timed out")
    .expect("Normal run failed");
    assert!(normal.ok);
    assert!(run_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == 30));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_unsaved_script_stop_while_paused_keeps_warm_kernel_intact() {
    if skip_without_netcoredbg(
        "csharp_debug_unsaved_script_stop_while_paused_keeps_warm_kernel_intact",
    ) {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());

    // Prime the warm kernel's cache via normal Run.
    let mut warm_events = Vec::new();
    let warm = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-warm",
            "Cache(\"key\", () => \"warm-value\").Dump();",
            Language::Csharp,
            |event| warm_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(warm.ok);
    assert!(warm_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == "warm-value"));

    // Start a Debug session on an unsaved script (path = None) and stop while paused.
    let source = "var x = 1;\nvar y = x + 1;\ny.Dump();\n";
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let handle = tokio::spawn(async move {
        sup.debug_language_at_with_data(
            "dbg-warm",
            source,
            Language::Csharp,
            None,
            &[2],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        )
        .await
    });

    let paused_line = timeout(Duration::from_secs(30), async {
        while let Some(event) = rx.recv().await {
            if let DebugEvent::Paused { line, .. } = event {
                return line;
            }
        }
        None
    })
    .await
    .expect("Timed out waiting for pause on unsaved script");
    assert_eq!(paused_line, Some(2));

    // Stop while paused must end cleanly without hanging.
    timeout(Duration::from_secs(10), supervisor.stop("dbg-warm"))
        .await
        .expect("Stop while paused hung");

    let debug_result = timeout(Duration::from_secs(10), handle)
        .await
        .expect("Debug task did not finish after Stop")
        .expect("Debug task panicked")
        .expect("Stop should return RunResult, not Err");
    assert!(debug_result.stopped);
    assert!(!debug_result.ok);

    // Warm kernel cache from normal Run must remain completely untouched.
    let mut after_events = Vec::new();
    let after = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-warm",
            "Cache(\"key\", () => \"recomputed\").Dump();",
            Language::Csharp,
            |event| after_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(after.ok);
    assert!(after_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == "warm-value"));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_saved_script_errors_preserve_real_path_and_script_flag() {
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("real_path_error.cs");
    let source = "var a = 1;\nthrow new InvalidOperationException(\"boom\");\n";
    std::fs::write(&script_path, source).unwrap();
    let path_str = script_path.to_string_lossy().into_owned();

    let supervisor = Supervisor::default();
    let mut events = Vec::new();
    let result = timeout(
        Duration::from_secs(30),
        supervisor.run_language_at(
            "saved-err",
            source,
            Language::Csharp,
            Some(&path_str),
            |e| events.push(e),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.ok);
    let error_dump = events
        .iter()
        .find(|event| event.method == "dump" && event.params["node"]["kind"] == "error")
        .expect("Expected error dump");
    let frames = error_dump.params["node"]["traceback"].as_array().unwrap();
    assert!(!frames.is_empty());
    assert_eq!(frames[0]["line"], 2);
    assert_eq!(frames[0]["script"], true);
    let expected = std::path::absolute(&script_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(frames[0]["file"], expected);

    // Non-C# languages return a clear error instead of starting a session.
    let unsupported = supervisor
        .debug_language_at_with_data(
            "py-1",
            "print(1)",
            Language::Python,
            None,
            &[1],
            None,
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(unsupported.contains("C#"));

    supervisor.shutdown().await;
}
