//! Lightweight standalone daemon hosting the ProjectKodiak coordination loopback API
//! and Shawn's optional LAN Relay Gate for headless CLI tests and demos.

use std::io::{self, Read};
use std::path::PathBuf;

use lore_core::coord_server::{start_coord_server, CoordServerOptions};

fn parse_arg(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find_map(|pair| {
        if pair[0] == flag {
            Some(pair[1].clone())
        } else {
            None
        }
    })
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let repo = parse_arg(&args, "--repo")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let config_dir = parse_arg(&args, "--config-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            lore_core::coord_channel::resolve_config_dir(None)
                .unwrap_or_else(|_| repo.join(".boards").join("coord-config"))
        });
    let shared_remote_dir = parse_arg(&args, "--shared-remote-dir").map(PathBuf::from);
    let actor_id = parse_arg(&args, "--actor").unwrap_or_else(|| "local-user".to_owned());
    let loopback_port: u16 = parse_arg(&args, "--port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let relay_enabled = has_flag(&args, "--relay");
    let relay_bind_addr =
        parse_arg(&args, "--relay-addr").unwrap_or_else(|| "127.0.0.1".to_owned());
    let relay_port: u16 = parse_arg(&args, "--relay-port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let opts = CoordServerOptions {
        repository_path: repo,
        config_dir,
        shared_remote_dir,
        actor_id,
        loopback_port,
        relay_enabled,
        relay_bind_addr,
        relay_port,
    };

    match start_coord_server(opts).await {
        Ok(handle) => {
            let line = serde_json::to_string(&handle.runtime).unwrap_or_else(|_| "{}".to_owned());
            println!("{line}");
            let _ = io::Write::flush(&mut io::stdout());
            // Run until stdin closes (parent process terminates or writes EOF).
            let _ = tokio::task::spawn_blocking(|| {
                let mut buf = [0u8; 64];
                let mut stdin = io::stdin();
                while let Ok(n) = stdin.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                }
            })
            .await;
            handle.shutdown();
        }
        Err(err) => {
            eprintln!(
                "{}",
                serde_json::json!({ "ok": false, "error": { "code": err.code, "message": err.message } })
            );
            std::process::exit(1);
        }
    }
}
