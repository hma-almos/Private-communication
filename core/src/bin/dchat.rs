//! Command-line client for testing the core without the app.
//!
//!   dchat <folder> init <name>     create an account
//!   dchat <folder> probe           phase 0: can this network do IPv6?
//!   dchat <folder> run             chat; type `help` for commands
//!
//! The device secret is kept in a plain file next to the data here. The app
//! keeps it in the platform key store instead. Set DCHAT_LOOPBACK=1 to let
//! two copies on one machine find each other.

use dc_core::api::{call, poll};
use serde_json::{json, Value};
use std::io::BufRead;
use std::path::Path;

fn secret(dir: &Path) -> anyhow::Result<String> {
    let f = dir.join("device.key");
    if !f.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&f, hex::encode(dc_core::crypto::random::<32>()))?;
    }
    Ok(std::fs::read_to_string(f)?.trim().to_string())
}

fn show(r: anyhow::Result<Value>) {
    match r {
        Ok(Value::Null) => println!("ok"),
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
        Err(e) => println!("error: {e}"),
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: dchat <folder> init <name> | probe | run");
        std::process::exit(2);
    }
    let dir = Path::new(&args[0]);
    let base = json!({
        "dir": dir.to_string_lossy(),
        "secret": secret(dir)?,
        "loopback": std::env::var("DCHAT_LOOPBACK").is_ok(),
        "passcode": std::env::var("DCHAT_PASSCODE").ok(),
    });
    let with = |extra: Value| {
        let mut v = base.clone();
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    match args[1].as_str() {
        "init" => {
            let name = args.get(2).cloned().unwrap_or_else(|| "Me".into());
            call("create", &with(json!({ "name": name })))?;
            println!("account created");
        }
        "probe" => {
            let addrs = dc_core::node::local_addrs(false);
            if addrs.is_empty() {
                println!("No usable IPv6 address on this device. Direct chat cannot work on this network.");
            } else {
                println!("IPv6 addresses:");
                addrs.iter().for_each(|a| println!("  {a}"));
                println!("Next: run `dchat <folder> run` on two devices and add each other to test a real connection.");
            }
        }
        "run" => {
            show(call("open", &base));
            show(call("net", &Value::Null));
            std::thread::spawn(|| loop {
                while let Some(e) = poll() {
                    println!("event {e}");
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            });
            for line in std::io::stdin().lock().lines() {
                let line = line?;
                let (cmd, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
                let (first, tail) = rest.split_once(' ').unwrap_or((rest, ""));
                let id = first.parse::<i64>().unwrap_or(0);
                match cmd {
                    "" => {}
                    "help" => println!("invite | add <link> | list | info <id> | send <id> <text> | file <id> <path> | show <id> | read <id> | verify <id> | net | backup <file> | move <code> | status | confirm | quit"),
                    "invite" => show(call("invite", &Value::Null)),
                    "add" => show(call("add_contact", &json!({ "link": rest }))),
                    "list" => show(call("contacts", &Value::Null)),
                    "info" => show(call("contact", &json!({ "id": id }))),
                    "send" => show(call("send", &json!({ "contact": id, "text": tail }))),
                    "file" => show(call("send_file", &json!({ "contact": id, "path": tail }))),
                    "join" => show(call("group_accept", &json!({ "id": first.parse::<i64>().unwrap_or(-1) }))),
                    "move" => show(call("transfer_send", &json!({ "link": rest }))),
                    "confirm" => show(call("transfer_confirm", &Value::Null)),
                    "status" => show(call("transfer_status", &Value::Null)),
                    "backup" => show(call("backup", &json!({ "path": rest }))),
                    "show" => show(call("messages", &json!({ "contact": id }))),
                    "read" => show(call("read", &json!({ "contact": id }))),
                    "verify" => show(call("set_verified", &json!({ "id": id, "verified": true }))),
                    "net" => show(call("net", &Value::Null)),
                    "quit" => break,
                    _ => println!("unknown command; type help"),
                }
            }
            call("close", &Value::Null)?;
        }
        _ => eprintln!("unknown command"),
    }
    Ok(())
}
