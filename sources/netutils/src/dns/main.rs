use std::net::ToSocketAddrs;
use std::{env, process};

fn main() {
    match env::args().nth(1).as_deref() {
        None | Some("-h") | Some("--help") => {
            eprintln!("Usage: dns HOSTNAME\nPrints the addresses of HOSTNAME (host shows more).");
            process::exit(if env::args().nth(1).is_none() { 1 } else { 0 });
        }
        Some(name) => match (name, 0).to_socket_addrs() {
            Ok(addrs) => {
                for addr in addrs {
                    println!("{}", addr.ip());
                }
            }
            Err(e) => {
                eprintln!("dns: {name}: {e}");
                process::exit(1);
            }
        },
    }
}
