//! Spawns the real server and talks JSON-RPC over stdio: handshake, tools/list, tools/call
//! (status, then search_files and largest_dirs once the index is ready, top_processes).

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Client {
    child: std::process::Child,
    out: BufReader<std::process::ChildStdout>,
    next: u64,
}

impl Client {
    fn send(&mut self, v: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "server closed stdout");
            let v: Value = serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("stdout must be JSON-RPC only: {e}: {line}"));
            if v["id"] == json!(id) {
                return v;
            }
        }
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        assert!(r["error"].is_null(), "{r}");
        r["result"].clone()
    }
}

fn body(result: &Value) -> Value {
    let t = result["content"][0]["text"].as_str().unwrap_or("null");
    serde_json::from_str(t).unwrap_or(Value::String(t.to_string()))
}

#[test]
fn stdio_roundtrip() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("proj").join("build")).unwrap();
    std::fs::write(d.path().join("proj").join("release-app.apk"), vec![0u8; 4096]).unwrap();
    std::fs::write(d.path().join("proj").join("build").join("big.bin"), vec![0u8; 2 << 20]).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_spacemonitor-lite-mcp"))
        .args(["--target", &d.path().display().to_string(), "--log-dir", &d.path().join("logs").display().to_string()])
        // Scratch index folder: never the user's.
        .env("SM_LITE_INDEX_DIR", d.path().join("index"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    let mut c = Client { out, child, next: 0 };

    let init = c.request("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "spacemonitor-lite", "{init}");
    c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let list = c.request("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for t in ["status", "largest_dirs", "folder_summary", "search_files", "find_duplicates", "top_processes"] {
        assert!(names.contains(&t), "{t} in {names:?}");
    }

    // The index is built in the background; status reports it.
    let t0 = Instant::now();
    loop {
        let s = body(&c.call("status", json!({})));
        if s["index"]["state"] == "ready" {
            assert_eq!(s["index"]["source"], "built", "no snapshot in a scratch folder: built here");
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "index not ready: {s}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = body(&c.call("search_files", json!({"query": "*.apk"})));
    assert_eq!(r["total"], 1, "{r}");
    assert!(r["results"][0]["path"].as_str().unwrap().ends_with("release-app.apk"));
    let l = body(&c.call("largest_dirs", json!({"depth": 2})));
    assert!(l["folders"].as_array().unwrap().iter().any(|f| f["path"].as_str().unwrap().ends_with("build")), "{l}");
    let p = body(&c.call("top_processes", json!({"limit": 3})));
    assert!(!p["programs"].as_array().unwrap().is_empty(), "{p}");
    // Nothing was written into the index folder: the server only reads snapshots.
    assert!(!d.path().join("index").exists());
    let _ = c.child.kill();
}
