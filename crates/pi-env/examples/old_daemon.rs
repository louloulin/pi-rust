//! A stand-in for a daemon released before `hello.features` (port of `test/old-daemon.ts`): it answers `hello` without
//! `features` and refuses every other operation as an unknown one, as such a daemon refuses `listFiles`. Started as
//! `old_daemon serve --token <hex>`.

use std::io::{Read, Write};

use serde_json::{Value, json};

fn send(kind: u8, id: u32, json: Value) {
    let body = serde_json::to_vec(&json).unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(&((9 + body.len()) as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&out).unwrap();
    stdout.flush().unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let token = args
        .iter()
        .position(|arg| arg == "--token")
        .and_then(|index| args.get(index + 1))
        .unwrap();
    println!("PI-ENV {token}");
    std::io::stdout().flush().unwrap();
    let mut stdin = std::io::stdin().lock();
    loop {
        let mut length = [0u8; 4];
        if stdin.read_exact(&mut length).is_err() {
            return;
        }
        let mut body = vec![0u8; u32::from_be_bytes(length) as usize];
        if stdin.read_exact(&mut body).is_err() {
            return;
        }
        let kind = body[0];
        let id = u32::from_be_bytes(body[1..5].try_into().unwrap());
        let json_length = u32::from_be_bytes(body[5..9].try_into().unwrap()) as usize;
        let json: Value = serde_json::from_slice(&body[9..9 + json_length]).unwrap_or(Value::Null);
        if kind != 1 {
            continue;
        }
        if json["op"] == "hello" {
            send(
                2,
                id,
                json!({
                    "protocol": 1, "version": "1.1.0", "os": "linux", "arch": "x86_64", "home": "/",
                    "separator": "/", "tmpdir": "/tmp", "cwd": "/", "driveCwds": {}, "pid": std::process::id(),
                }),
            );
        } else {
            send(
                3,
                id,
                json!({ "code": "EINVAL", "message": format!("unknown operation {}", json["op"].as_str().unwrap_or("")) }),
            );
        }
    }
}
