// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! OpenCabinet Review's session server (RFC-0004 §7): holds review
//! sessions for people who are not on the same network.
//!
//! ```text
//! opencabinet-review-server --address review.example.org [--port 47100] [--data DIR]
//! ```
//!
//! It prints the server address people paste into Review's Session panel
//! (`ocs2:…`). Its certificate and its key for new rooms are kept in the
//! data folder, so the address stays the same between runs; keep that
//! folder private.
//!
//! This program is free software under the GNU Affero General Public
//! License, version 3 or later: if you run it for others, you must offer
//! them its source, with your changes.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use opencabinet_session::PORT;
use opencabinet_session::server::{Identity, Server, Settings, room_key_kept_in};

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
struct Options {
    address: String,
    port: u16,
    data: PathBuf,
    bind: Ipv4Addr,
    /// Whether anyone who reaches the server may start a session.
    open: bool,
    max_connections: usize,
    max_message_mb: u32,
    max_memory_mb: u64,
}

const VERSION: &str = concat!("opencabinet-review-server ", env!("CARGO_PKG_VERSION"));

const USAGE: &str = "usage: opencabinet-review-server --address NAME [options]

  --address NAME          the name or IPv4 address people reach this server at
  --port PORT             the port to listen on (default 47100)
  --data DIR              where the server keeps its certificate and keys
                          (default ./review-server)
  --bind IPV4             the address to listen on, such as this machine's
                          Tailscale address (default 0.0.0.0, every address)
  --max-connections N     the most connections at once (default 64)
  --max-message-mb N      the largest drawing or message taken (default 512)
  --max-memory-mb N       the most memory rooms may take together (default 1024)
  --open                  let anyone who reaches the server start a session,
                          without the key in its address (ocs1:…)";

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{name} needs a whole number"))
}

fn options(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut address = None;
    let mut options = Options {
        address: String::new(),
        port: PORT,
        data: PathBuf::from("review-server"),
        bind: Ipv4Addr::UNSPECIFIED,
        open: false,
        max_connections: 64,
        max_message_mb: 512,
        max_memory_mb: 1024,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--address" => address = Some(value()?),
            "--port" => options.port = number("--port", &value()?)?,
            "--data" => options.data = PathBuf::from(value()?),
            "--bind" => {
                options.bind = value()?
                    .parse()
                    .map_err(|_| "--bind needs an IPv4 address")?;
            }
            "--max-connections" => {
                options.max_connections = number("--max-connections", &value()?)?;
            }
            "--max-message-mb" => options.max_message_mb = number("--max-message-mb", &value()?)?,
            "--max-memory-mb" => options.max_memory_mb = number("--max-memory-mb", &value()?)?,
            "--open" => options.open = true,
            "--help" | "-h" => return Err(String::new()),
            "--version" | "-V" => return Err(VERSION.into()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    if options.max_connections == 0 || options.max_message_mb == 0 || options.max_memory_mb == 0 {
        return Err("the limits need to be more than 0".into());
    }
    if options.max_message_mb > 512 {
        return Err("--max-message-mb can be at most 512".into());
    }
    options.address = address.ok_or("--address is needed")?;
    Ok(options)
}

/// Prints a line at once, even through a pipe.
fn say(line: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn main() -> ExitCode {
    let options = match options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(why) if why == VERSION => {
            println!("{VERSION}");
            return ExitCode::SUCCESS;
        }
        Err(why) => {
            if !why.is_empty() {
                eprintln!("{why}\n");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let room_key = if options.open {
        Ok(None)
    } else {
        room_key_kept_in(&options.data).map(Some)
    };
    let settings = room_key.map(|room_key| Settings {
        room_key,
        max_connections: options.max_connections,
        max_message: options.max_message_mb * 1024 * 1024,
        max_memory: options.max_memory_mb * 1024 * 1024,
        log: Arc::new(say),
    });
    let started = settings.and_then(|settings| {
        Identity::kept_in(&options.data).and_then(|identity| {
            Server::start_with(
                SocketAddr::from((options.bind, options.port)),
                &options.address,
                &identity,
                settings,
            )
        })
    });
    let server = match started {
        Ok(server) => server,
        Err(why) => {
            eprintln!("Cannot start: {why}");
            return ExitCode::FAILURE;
        }
    };
    say(&format!(
        "OpenCabinet Review session server {}",
        env!("CARGO_PKG_VERSION")
    ));
    say(&format!(
        "Listening on {}:{}; up to {} connections, {} MB a drawing, {} MB for all rooms",
        options.bind,
        server.address.port,
        options.max_connections,
        options.max_message_mb,
        options.max_memory_mb
    ));
    if options.open {
        say("Open: anyone who reaches this server can start a session on it");
    }
    say("Server address, for Review's Session panel:");
    say(&server.address.to_string());
    say(&format!("Source: {}", env!("CARGO_PKG_REPOSITORY")));
    let mut last = None;
    loop {
        std::thread::sleep(Duration::from_secs(60));
        let now = (
            server.rooms(),
            server.connections(),
            server.bytes() / 1_048_576,
        );
        if last != Some(now) {
            say(&format!(
                "{} rooms, {} connections, {} MB",
                now.0, now.1, now.2
            ));
            last = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn the_command_line_is_read() {
        let read = options(args(
            "--address review.example.org --port 9000 --data /srv/r --bind 100.64.0.7 \
             --max-connections 8 --max-message-mb 200 --max-memory-mb 1500 --open",
        ))
        .unwrap();
        assert_eq!(
            read,
            Options {
                address: "review.example.org".into(),
                port: 9000,
                data: PathBuf::from("/srv/r"),
                bind: Ipv4Addr::new(100, 64, 0, 7),
                open: true,
                max_connections: 8,
                max_message_mb: 200,
                max_memory_mb: 1500,
            }
        );
        let plain = options(args("--address 10.0.0.2")).unwrap();
        assert_eq!(plain.port, PORT);
        assert_eq!(plain.bind, Ipv4Addr::UNSPECIFIED);
        assert!(!plain.open);
        assert!(options(args("--port 9000")).is_err());
        assert!(options(args("--address a --port x")).is_err());
        assert!(options(args("--address a --bind tailscale")).is_err());
        assert!(options(args("--address a --max-connections 0")).is_err());
        assert!(options(args("--address a --max-message-mb 600")).is_err());
        assert!(options(args("--what")).is_err());
        assert_eq!(options(args("--version")).unwrap_err(), VERSION);
    }
}
