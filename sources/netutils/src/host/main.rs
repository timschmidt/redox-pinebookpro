//! host and nslookup: DNS lookups, sent to the system's name server (or
//! one given on the command line) and printed in the formats of BIND's
//! tools. The program behaves as nslookup when called by that name.
//!
//!   host [-t TYPE] [-a] [-W SECS] [-R TRIES] NAME|ADDRESS [SERVER]
//!   nslookup [-type=TYPE] NAME|ADDRESS [SERVER]
//!
//! An IPv4 or IPv6 address is looked up in reverse (PTR). Without -t,
//! host asks for the A, AAAA and MX records and nslookup for A and AAAA.

mod dns;

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::process::ExitCode;
use std::time::Duration;

use dns::{Rcode, Record, RecordData, Response};

/// Where the name server is kept: Redox's netstack writes it to
/// /etc/net/dns; other systems use resolv.conf.
fn system_server() -> Option<IpAddr> {
    if let Ok(text) = std::fs::read_to_string("/etc/net/dns") {
        if let Ok(ip) = text.trim().parse() {
            return Some(ip);
        }
    }
    let text = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .find_map(|rest| rest.trim().parse().ok())
}

fn reverse_name(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
        }
        IpAddr::V6(v6) => {
            let mut name = String::new();
            for byte in v6.octets().iter().rev() {
                name += &format!("{:x}.{:x}.", byte & 0xf, byte >> 4);
            }
            name + "ip6.arpa"
        }
    }
}

struct Options {
    nslookup: bool,
    types: Vec<u16>,
    explicit_type: bool,
    timeout: Duration,
    tries: u32,
    name: String,
    server: Option<String>,
}

fn usage(nslookup: bool) -> ExitCode {
    if nslookup {
        eprintln!("Usage: nslookup [-type=TYPE] NAME|ADDRESS [SERVER]");
    } else {
        eprintln!("Usage: host [-t TYPE] [-a] [-W SECS] [-R TRIES] NAME|ADDRESS [SERVER]");
    }
    ExitCode::from(1)
}

fn parse_args() -> Result<Options, ExitCode> {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    let nslookup = argv0.rsplit('/').next() == Some("nslookup");
    let mut opts = Options {
        nslookup,
        types: Vec::new(),
        explicit_type: false,
        timeout: Duration::from_secs(if nslookup { 2 } else { 5 }),
        tries: 2,
        name: String::new(),
        server: None,
    };
    let mut positional = Vec::new();
    let args: Vec<String> = args.collect();
    let mut i = 0;
    let set_type = |opts: &mut Options, name: &str| -> Result<(), ExitCode> {
        match dns::type_code(name) {
            Some(code) => {
                opts.types = vec![code];
                opts.explicit_type = true;
                Ok(())
            }
            None => {
                eprintln!("invalid type: {name}");
                Err(ExitCode::from(1))
            }
        }
    };
    while i < args.len() {
        let arg = &args[i];
        let value = |i: &mut usize| -> Result<String, ExitCode> {
            *i += 1;
            args.get(*i).cloned().ok_or_else(|| usage(nslookup))
        };
        if nslookup {
            let lower = arg.to_ascii_lowercase();
            if let Some(t) = lower
                .strip_prefix("-type=")
                .or_else(|| lower.strip_prefix("-query="))
                .or_else(|| lower.strip_prefix("-q="))
            {
                set_type(&mut opts, t)?;
            } else if let Some(t) = lower.strip_prefix("-timeout=") {
                opts.timeout = Duration::from_secs(t.parse().map_err(|_| usage(true))?);
            } else if let Some(t) = lower.strip_prefix("-retry=") {
                opts.tries = t.parse().map_err(|_| usage(true))?;
            } else if arg == "-h" || arg == "--help" {
                usage(true);
                return Err(ExitCode::SUCCESS);
            } else if arg.starts_with('-') && arg.len() > 1 {
                return Err(usage(true));
            } else {
                positional.push(arg.clone());
            }
        } else {
            match arg.as_str() {
                "-t" => set_type(&mut opts, &value(&mut i)?)?,
                "-a" | "-v" => {
                    opts.types = vec![dns::TYPE_ANY];
                    opts.explicit_type = true;
                }
                "-W" => {
                    let secs = value(&mut i)?;
                    opts.timeout = Duration::from_secs(secs.parse().map_err(|_| usage(false))?);
                }
                "-R" => opts.tries = value(&mut i)?.parse().map_err(|_| usage(false))?,
                "-4" | "-6" | "-r" => {}
                "-h" | "--help" => {
                    usage(false);
                    return Err(ExitCode::SUCCESS);
                }
                a if a.starts_with('-') && a.len() > 1 => return Err(usage(false)),
                _ => positional.push(arg.clone()),
            }
        }
        i += 1;
    }
    match positional.len() {
        1 | 2 => {
            opts.name = positional[0].clone();
            opts.server = positional.get(1).cloned();
        }
        _ => return Err(usage(nslookup)),
    }
    opts.tries = opts.tries.max(1);
    Ok(opts)
}

fn main() -> ExitCode {
    let mut opts = match parse_args() {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    let prog = if opts.nslookup { "nslookup" } else { "host" };

    let server: SocketAddr = match &opts.server {
        Some(server) => match (server.as_str(), 53)
            .to_socket_addrs()
            .map(|mut a| a.next())
        {
            Ok(Some(addr)) => addr,
            _ => {
                eprintln!("{prog}: couldn't get address for '{server}': not found");
                return ExitCode::from(1);
            }
        },
        None => match system_server() {
            Some(ip) => SocketAddr::new(ip, 53),
            None => {
                eprintln!("{prog}: no name server (/etc/net/dns, /etc/resolv.conf)");
                return ExitCode::from(1);
            }
        },
    };

    // An address is looked up in reverse.
    let reverse = opts.name.parse::<IpAddr>().ok();
    if let Some(ip) = reverse {
        opts.name = reverse_name(ip);
        if !opts.explicit_type {
            opts.types = vec![dns::TYPE_PTR];
        }
    }
    if opts.types.is_empty() {
        opts.types = if opts.nslookup {
            vec![dns::TYPE_A, dns::TYPE_AAAA]
        } else {
            vec![dns::TYPE_A, dns::TYPE_AAAA, dns::TYPE_MX]
        };
    }

    if opts.nslookup {
        println!(
            "Server:\t\t{}",
            opts.server.as_deref().unwrap_or(&server.ip().to_string())
        );
        println!("Address:\t{}#{}\n", server.ip(), server.port());
    } else if opts.server.is_some() {
        println!("Using domain server:");
        println!("Name: {}", opts.server.as_deref().unwrap_or_default());
        println!("Address: {}#{}", server.ip(), server.port());
        println!("Aliases: \n");
    }

    let mut failed = false;
    let mut printed_header = false;
    let mut shown_aliases = Vec::new();
    for &qtype in &opts.types {
        let response = match dns::query(server, &opts.name, qtype, opts.timeout, opts.tries) {
            Ok(response) => response,
            Err(e) => {
                println!(";; communications error to {server}: {e}");
                failed = true;
                break;
            }
        };
        match response.rcode {
            Rcode::NoError => {}
            rcode => {
                if opts.nslookup {
                    println!("** server can't find {}: {}", opts.name, rcode.name());
                } else {
                    println!(
                        "Host {} not found: {}({})",
                        opts.name.trim_end_matches('.'),
                        rcode.code(),
                        rcode.name()
                    );
                }
                failed = true;
                break;
            }
        }
        if opts.nslookup {
            print_nslookup(&response, &mut printed_header, &mut shown_aliases);
        } else {
            print_host(&response, &opts, qtype, &mut shown_aliases);
        }
    }
    if opts.nslookup && !failed && !printed_header {
        println!("*** Can't find {}: No answer", opts.name);
    }
    if opts.nslookup {
        println!();
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn owner(name: &str) -> &str {
    name.trim_end_matches('.')
}

fn print_host(response: &Response, opts: &Options, qtype: u16, aliases: &mut Vec<String>) {
    let answers: Vec<&Record> = response.answers.iter().collect();
    if qtype == dns::TYPE_ANY {
        for record in answers {
            println!("{}", record.zone_line());
        }
        return;
    }
    let mut found = false;
    for record in answers {
        let name = owner(&record.name);
        let line = match &record.data {
            RecordData::Cname(target) => {
                // Each type's answer repeats the alias: show it once.
                if aliases.contains(&record.name) {
                    continue;
                }
                aliases.push(record.name.clone());
                format!("{name} is an alias for {target}.")
            }
            _ if record.rtype != qtype => continue,
            RecordData::A(ip) => format!("{name} has address {ip}"),
            RecordData::Aaaa(ip) => format!("{name} has IPv6 address {ip}"),
            RecordData::Mx(pref, host) => format!("{name} mail is handled by {pref} {host}."),
            RecordData::Ns(host) => format!("{name} name server {host}."),
            RecordData::Ptr(host) => format!("{name} domain name pointer {host}."),
            RecordData::Txt(strings) => {
                format!("{name} descriptive text {}", dns::quote_txt(strings))
            }
            RecordData::Hinfo(..) | RecordData::Caa(..) => format!(
                "{name} has {} record {}",
                dns::type_name(record.rtype),
                record.data
            ),
            RecordData::Soa(..) => format!("{name} has SOA record {}", record.data),
            RecordData::Srv(..) => format!("{name} has SRV record {}", record.data),
            RecordData::Other(..) => format!(
                "{name} has {} record {}",
                dns::type_name(record.rtype),
                record.data
            ),
        };
        if record.rtype == qtype {
            found = true;
        }
        println!("{line}");
    }
    if !found && opts.explicit_type {
        println!(
            "{} has no {} record",
            owner(&opts.name),
            dns::type_name(qtype)
        );
    }
}

fn print_nslookup(response: &Response, header: &mut bool, aliases: &mut Vec<String>) {
    for record in &response.answers {
        if !*header {
            if !response.authoritative {
                println!("Non-authoritative answer:");
            }
            *header = true;
        }
        let name = owner(&record.name);
        match &record.data {
            RecordData::Cname(target) => {
                if !aliases.contains(&record.name) {
                    aliases.push(record.name.clone());
                    println!("{name}\tcanonical name = {target}.");
                }
            }
            RecordData::A(ip) => println!("Name:\t{name}\nAddress: {ip}"),
            RecordData::Aaaa(ip) => println!("Name:\t{name}\nAddress: {ip}"),
            RecordData::Ptr(host) => println!("{name}\tname = {host}."),
            RecordData::Mx(pref, host) => println!("{name}\tmail exchanger = {pref} {host}."),
            RecordData::Ns(host) => println!("{name}\tnameserver = {host}."),
            RecordData::Txt(strings) => println!("{name}\ttext = {}", dns::quote_txt(strings)),
            data => println!("{name}\t{} = {data}", dns::type_name(record.rtype)),
        }
    }
}
