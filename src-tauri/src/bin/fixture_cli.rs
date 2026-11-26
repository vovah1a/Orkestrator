//! Test-only process fixture. The normal Tauri build omits this binary.
use std::{
    io::{Read, Write},
    process::Command,
    thread,
    time::Duration,
};
fn check_delegate(writer: bool) -> serde_json::Value {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let mut mcp = Command::new("/run/ork/delegate-mcp")
        .arg("--broker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());
    let mut serial = 0;
    let mut rpc = |method: &str, params: Value| {
        serial += 1;
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":serial,"method":method,"params":params})
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut buf = String::new();
        stdout.read_line(&mut buf).unwrap();
        let reply: Value = serde_json::from_str(&buf).unwrap();
        assert_eq!(reply["id"], serial);
        reply["result"].clone()
    };
    assert_eq!(
        rpc("initialize", json!({}))["serverInfo"]["name"],
        "orkestrator"
    );
    let mut tool = |name: &str, args: Value| {
        let v = rpc("tools/call", json!({"name":name,"arguments":args}));
        serde_json::from_str::<Value>(v["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let goals = if writer {
        std::fs::write("parent.txt", "parent-only change").unwrap();
        vec!["write-a", "write-b"]
    } else {
        vec!["Read-only fixture child"]
    };
    let mut ids = Vec::new();
    for goal in goals {
        let reply = tool("delegate_start", json!({"goal":goal,"artifacts":[]}));
        ids.push(
            reply["attemptId"]
                .as_str()
                .expect("reserved child")
                .to_owned(),
        );
    }
    assert_eq!(
        tool("delegate_start", json!({"goal":"extra","artifacts":[]}))["error"],
        "delegate_limit"
    );
    let mut mounts = std::collections::BTreeSet::new();
    let mut result = Value::Null;
    for id in ids {
        let args = json!({"attemptId":id});
        let until = std::time::Instant::now() + Duration::from_secs(6);
        loop {
            result = tool("delegate_result", args.clone());
            if result.get("error").is_none() {
                break;
            }
            assert_eq!(result["error"], "not_ready");
            assert_ne!(tool("delegate_status", args.clone())["status"], "failed");
            assert!(std::time::Instant::now() < until);
            thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(result["result"]["fixture"], true);
        if writer {
            let mount = result["result"]["summary"].as_str().unwrap();
            assert_ne!(mount, std::env::current_dir().unwrap().to_str().unwrap());
            assert!(mounts.insert(mount.to_owned()));
        }
    }
    drop(stdin);
    assert!(mcp.wait().unwrap().success());
    result
}
fn main() {
    let case = std::env::args().nth(1).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    match case.as_str() {
        "probe-isolation" => {
            let endpoint = std::env::args().nth(2).unwrap().parse().unwrap();
            let can_connect =
                std::net::TcpStream::connect_timeout(&endpoint, Duration::from_millis(300)).is_ok();
            let readable = std::fs::read("visible").is_ok();
            let wrote = std::fs::write("should-stay-private", b"probe").is_ok();
            writeln!(out,"{}",serde_json::json!({"type":"output","text":serde_json::json!({"readable":readable,"writable":wrote,"network":can_connect}).to_string()})).unwrap();
            writeln!(out, "{}", serde_json::json!({"type":"finished","ok":true})).unwrap();
        }
        "stage" => {
            let mut raw = String::new();
            std::io::stdin().read_to_string(&mut raw).unwrap();
            let input: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if let Ok(hold) = std::fs::File::open(".fixture-wait") {
                hold.lock_shared().unwrap();
                while std::path::Path::new(".fixture-wait").exists() {
                    thread::sleep(Duration::from_millis(100));
                }
            }
            thread::sleep(Duration::from_millis(650));
            let mut result = serde_json::json!({"fixture":true,"stage":input["stage"],"criteriaMet":true,"summary":"Тестовый результат"});
            if input.get("goal").is_some() {
                while std::path::Path::new(".fixture-child-wait").exists() {
                    thread::sleep(Duration::from_millis(50));
                }
                assert_eq!(input["maxSubagents"], 0);
                assert!(!std::path::Path::new("/run/ork/broker.sock").exists());
                match input["goal"].as_str() {
                    Some(goal @ ("write-a" | "write-b")) => {
                        assert!(!std::path::Path::new("parent.txt").exists());
                        let path = if std::path::Path::new("fixture-merge-conflict").exists() {
                            "same.txt"
                        } else {
                            goal
                        };
                        std::fs::write(path, goal).unwrap();
                        result["summary"] = serde_json::json!(std::env::current_dir().unwrap());
                    }
                    _ => assert!(std::fs::File::create("child-write-probe").is_err()),
                }
            } else if std::path::Path::new("/run/ork/broker.sock").exists() {
                let delegated = check_delegate(matches!(
                    input["role"].as_str(),
                    Some("smallExecutor" | "largeExecutor")
                ));
                result["summary"] =
                    serde_json::json!(format!("Committed delegate {}", delegated["versionId"]));
            }
            if input["role"] == "analyst" {
                result["evidence"] = serde_json::json!({"harness":{"rules":[],"checks":[]}});
            }
            if input["role"] == "analyst"
                && std::path::Path::new("fixture-required-check").is_file()
            {
                result["evidence"]["harness"]["checks"] = serde_json::json!([{"source":"fixture-required-check","text":"Acceptance file is nonempty","argv":["/usr/bin/test","-s","acceptance.txt"]}]);
            }
            if input["role"] == "analyst"
                && std::path::Path::new("fixture-parallel-check").is_file()
            {
                result["evidence"]["harness"]["checks"] = serde_json::json!([{"source":"fixture-parallel-check","text":"Merged parent and both delegates","argv":["/usr/bin/test","-s","parent.txt","-a","-s","write-a","-a","-s","write-b"]}]);
            }
            if input["role"] == "codeReviewer" || input["role"] == "tester" {
                result["evidence"] = serde_json::json!({"reviewed":input["code"]["version"]});
            }
            if input["role"] == "specReviewer" {
                result["evidence"] = serde_json::json!({"reviewed":input["specification"]});
            }
            if input["role"] == "decomposer" {
                result["evidence"] = serde_json::json!({"items": [
                    {"key":"one","criteria":"Fixture A","dependencies":[]},{"key":"two","criteria":"Fixture B","dependencies":[]},{"key":"three","criteria":"Fixture C","dependencies":["one","two"]}
                ]});
            }
            writeln!(
                out,
                "{}",
                serde_json::json!({"type":"output","text":result.to_string()})
            )
            .unwrap();
            writeln!(out, "{}", serde_json::json!({"type":"finished","ok":true})).unwrap();
        }
        "fragmented" => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).unwrap();
            for part in [
                "{\"type\":\"output",
                "\",\"text\":",
                &serde_json::to_string(&input).unwrap(),
                "}\n",
            ] {
                out.write_all(part.as_bytes()).unwrap();
                out.flush().unwrap();
            }
            eprintln!("fixture-private-sentinel");
            writeln!(out, "{{\"type\":\"finished\",\"ok\":true}}").unwrap();
        }
        "empty" => {}
        "large" => {
            let bytes = [b'a'; 8192];
            for _ in 0..36 {
                out.write_all(&bytes).unwrap()
            }
            out.write_all(b"\n").unwrap();
        }
        "tree" => {
            use std::os::unix::process::CommandExt;
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.arg("hold-lock");
            // The descendant changes process group to exercise namespace containment.
            child.process_group(0);
            let mut child = child.spawn().unwrap();
            writeln!(out, "{{\"type\":\"output\",\"text\":\"ready\"}}").unwrap();
            out.flush().unwrap();
            child.wait().unwrap();
        }
        "hold-lock" => {
            let file = std::fs::File::create("owned.lock").unwrap();
            file.lock().unwrap();
            std::fs::write("locked", b"1").unwrap();
            thread::sleep(Duration::from_secs(60));
        }
        "mark" => {
            std::fs::write("spawned", b"1").unwrap();
        }
        "hold" => thread::sleep(Duration::from_secs(60)),
        _ => std::process::exit(2),
    }
}
