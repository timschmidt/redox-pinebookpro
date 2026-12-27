//! LE Security Manager, initiator side: LE legacy pairing with Just Works
//! (we have no display or keyboard to show or enter a passkey), bonding
//! (the peripheral's long term key is stored in `BOND_FILE`) and
//! encryption with a stored key on reconnection.
//!
//! The AES-128 function e() runs in the controller (HCI LE Encrypt); its
//! parameters are little-endian like all SMP values, so c1 and s1 work on
//! the byte order of the PDUs.
//!
//! Reference: Bluetooth Core Specification v5.3 Vol 3 Part H.

use std::io::Read;
use std::time::Duration;

use log::{info, warn};

use crate::hci::fmt_addr;
use crate::le::{u16le, CID_SMP};
use crate::Controller;

pub const BOND_FILE: &str = "/var/lib/bluetooth/le-bonds";

const OP_LE_ENCRYPT: u16 = 0x2017;

const PAIRING_REQUEST: u8 = 0x01;
const PAIRING_RESPONSE: u8 = 0x02;
const PAIRING_CONFIRM: u8 = 0x03;
const PAIRING_RANDOM: u8 = 0x04;
const PAIRING_FAILED: u8 = 0x05;
const ENCRYPTION_INFORMATION: u8 = 0x06;
const CENTRAL_IDENTIFICATION: u8 = 0x07;
const IDENTITY_INFORMATION: u8 = 0x08;
const IDENTITY_ADDRESS_INFORMATION: u8 = 0x09;

/// NoInputNoOutput.
const IO_CAPABILITY: u8 = 0x03;
/// Bonding, no MITM, no Secure Connections.
const AUTH_REQ: u8 = 0x01;
/// We ask for the encryption key and the identity key.
const RESPONDER_KEYS: u8 = 0x03;
const SMP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Bond {
    pub addr: [u8; 6],
    pub addr_type: u8,
    pub ltk: [u8; 16],
    pub ediv: u16,
    pub rand: [u8; 8],
    pub irk: Option<[u8; 16]>,
    pub name: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

pub fn parse_addr(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut a = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        a[5 - i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(a)
}

impl Bond {
    fn to_line(&self) -> String {
        format!(
            "{} {} {} {} {} {} {}",
            fmt_addr(&self.addr),
            if self.addr_type == 0 { "public" } else { "random" },
            hex(&self.ltk),
            self.ediv,
            hex(&self.rand),
            self.irk.map(|k| hex(&k)).unwrap_or_else(|| "-".into()),
            self.name
        )
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut it = line.splitn(7, ' ');
        Some(Self {
            addr: parse_addr(it.next()?)?,
            addr_type: u8::from(it.next()? != "public"),
            ltk: unhex(it.next()?)?,
            ediv: it.next()?.parse().ok()?,
            rand: unhex(it.next()?)?,
            irk: unhex(it.next()?),
            name: it.next().unwrap_or("").to_string(),
        })
    }
}

pub fn load_bonds() -> Vec<Bond> {
    match std::fs::read_to_string(BOND_FILE) {
        Ok(s) => s.lines().filter_map(Bond::from_line).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn save_bonds(bonds: &[Bond]) {
    let text: String = bonds.iter().map(|b| b.to_line() + "\n").collect();
    let dir = std::path::Path::new(BOND_FILE).parent().unwrap();
    let result = std::fs::create_dir_all(dir).and_then(|()| {
        let tmp = format!("{BOND_FILE}.new");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, BOND_FILE)
    });
    if let Err(err) = result {
        warn!("cannot save {BOND_FILE}: {err}");
    }
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    std::fs::File::open("/scheme/rand")
        .and_then(|mut f| f.read_exact(&mut out))
        .map_err(|err| format!("no random numbers: {err}"))?;
    Ok(out)
}

fn xor(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

impl Controller {
    /// e(key, plaintext), both little-endian.
    fn aes(&mut self, key: &[u8; 16], data: &[u8; 16]) -> Result<[u8; 16], String> {
        let mut p = key.to_vec();
        p.extend_from_slice(data);
        let r = self.hci.command(OP_LE_ENCRYPT, &p)?;
        r.get(1..17)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| "short LE Encrypt reply".into())
    }

    /// The confirm value function c1 (Vol 3 Part H 2.2.3).
    #[allow(clippy::too_many_arguments)]
    fn c1(
        &mut self,
        k: &[u8; 16],
        r: &[u8; 16],
        preq: &[u8; 7],
        pres: &[u8; 7],
        iat: u8,
        ia: &[u8; 6],
        rat: u8,
        ra: &[u8; 6],
    ) -> Result<[u8; 16], String> {
        let mut p1 = [0u8; 16];
        p1[0] = iat;
        p1[1] = rat;
        p1[2..9].copy_from_slice(preq);
        p1[9..16].copy_from_slice(pres);
        let mut p2 = [0u8; 16];
        p2[0..6].copy_from_slice(ra);
        p2[6..12].copy_from_slice(ia);
        let x = self.aes(k, &xor(r, &p1))?;
        self.aes(k, &xor(&x, &p2))
    }

    /// The key generation function s1: STK = e(k, r1' || r2').
    fn s1(&mut self, k: &[u8; 16], r1: &[u8; 16], r2: &[u8; 16]) -> Result<[u8; 16], String> {
        let mut r = [0u8; 16];
        r[0..8].copy_from_slice(&r2[0..8]);
        r[8..16].copy_from_slice(&r1[0..8]);
        self.aes(k, &r)
    }

    fn smp_send(&mut self, handle: u16, pdu: &[u8]) -> Result<(), String> {
        self.send_l2cap(handle, CID_SMP, pdu)
    }

    /// Waits for the SMP PDU `op` (or Pairing Failed).
    fn smp_wait(&mut self, handle: u16, op: u8) -> Result<Vec<u8>, String> {
        let pdu = self.wait_frame(handle, CID_SMP, SMP_TIMEOUT, |f| {
            f[0] == op || f[0] == PAIRING_FAILED
        })?;
        if pdu[0] == PAIRING_FAILED {
            return Err(format!(
                "pairing failed, reason {:#04x}",
                pdu.get(1).copied().unwrap_or(0)
            ));
        }
        Ok(pdu)
    }

    fn smp_fail(&mut self, handle: u16, reason: u8, msg: String) -> String {
        let _ = self.smp_send(handle, &[PAIRING_FAILED, reason]);
        msg
    }

    /// LE legacy pairing, Just Works, as the initiator. Encrypts the link
    /// with the short term key and collects the peer's keys.
    pub fn pair(&mut self, handle: u16) -> Result<Bond, String> {
        let (addr, addr_type) = {
            let c = self.conn(handle).ok_or("disconnected")?;
            (c.addr, c.addr_type)
        };
        self.clear_frames(handle, CID_SMP);
        let preq: [u8; 7] = [
            PAIRING_REQUEST,
            IO_CAPABILITY,
            0, // no OOB data
            AUTH_REQ,
            16, // maximum key size
            0,  // we distribute no keys
            RESPONDER_KEYS,
        ];
        self.smp_send(handle, &preq)?;
        let rsp = self.smp_wait(handle, PAIRING_RESPONSE)?;
        let pres: [u8; 7] = rsp
            .get(0..7)
            .and_then(|b| b.try_into().ok())
            .ok_or("short Pairing Response")?;
        let key_size = pres[4].min(16);
        if key_size < 7 {
            return Err(self.smp_fail(handle, 0x06, format!("key size {key_size} too small")));
        }
        let responder_keys = pres[6] & RESPONDER_KEYS;
        info!(
            "pairing with {}: io capability {:#04x}, auth {:#04x}, key size {key_size}, keys {responder_keys:#04x}",
            fmt_addr(&addr),
            pres[1],
            pres[3]
        );

        let tk = [0u8; 16]; // Just Works
        let ia = self.addr;
        let mrand: [u8; 16] = random()?;
        let mconfirm = self.c1(&tk, &mrand, &preq, &pres, 0, &ia, addr_type, &addr)?;
        self.smp_send(handle, &[&[PAIRING_CONFIRM][..], &mconfirm].concat())?;
        let sconfirm = self.smp_wait(handle, PAIRING_CONFIRM)?;
        self.smp_send(handle, &[&[PAIRING_RANDOM][..], &mrand].concat())?;
        let srand_pdu = self.smp_wait(handle, PAIRING_RANDOM)?;
        let srand: [u8; 16] = srand_pdu
            .get(1..17)
            .and_then(|b| b.try_into().ok())
            .ok_or("short Pairing Random")?;
        let check = self.c1(&tk, &srand, &preq, &pres, 0, &ia, addr_type, &addr)?;
        if sconfirm.get(1..17) != Some(&check[..]) {
            return Err(self.smp_fail(handle, 0x04, "confirm value mismatch".into()));
        }
        let mut stk = self.s1(&tk, &srand, &mrand)?;
        for b in stk.iter_mut().skip(usize::from(key_size)) {
            *b = 0;
        }
        self.encrypt(handle, &stk, 0, &[0; 8])?;

        let mut bond = Bond {
            addr,
            addr_type,
            ltk: [0; 16],
            ediv: 0,
            rand: [0; 8],
            irk: None,
            name: String::new(),
        };
        if responder_keys & 1 != 0 {
            let info = self.smp_wait(handle, ENCRYPTION_INFORMATION)?;
            bond.ltk = info.get(1..17).and_then(|b| b.try_into().ok()).ok_or("short key")?;
            let id = self.smp_wait(handle, CENTRAL_IDENTIFICATION)?;
            if id.len() < 11 {
                return Err("short Central Identification".into());
            }
            bond.ediv = u16le(&id[1..3]);
            bond.rand = id[3..11].try_into().unwrap();
        } else {
            warn!("{} distributes no long term key; not bonding", fmt_addr(&addr));
        }
        if responder_keys & 2 != 0 {
            let info = self.smp_wait(handle, IDENTITY_INFORMATION)?;
            bond.irk = info.get(1..17).and_then(|b| b.try_into().ok());
            let id = self.smp_wait(handle, IDENTITY_ADDRESS_INFORMATION)?;
            if id.len() >= 8 {
                let id_addr: [u8; 6] = id[2..8].try_into().unwrap();
                if id_addr != addr {
                    info!(
                        "{} has identity address {}",
                        fmt_addr(&addr),
                        fmt_addr(&id_addr)
                    );
                }
            }
        }
        info!("paired with {}", fmt_addr(&addr));
        Ok(bond)
    }

    /// Encrypts the link: with the stored key when bonded, else by pairing
    /// (and storing the new bond).
    pub fn secure(&mut self, handle: u16) -> Result<(), String> {
        let (addr, encrypted) = {
            let c = self.conn(handle).ok_or("disconnected")?;
            (c.addr, c.encrypted)
        };
        if encrypted {
            return Ok(());
        }
        let mut bonds = load_bonds();
        if let Some(b) = bonds.iter().find(|b| b.addr == addr).cloned() {
            match self.encrypt(handle, &b.ltk, b.ediv, &b.rand) {
                Ok(()) => {
                    info!("encrypted the link to {} with the stored key", fmt_addr(&addr));
                    if let Some(c) = self.conn_mut(handle) {
                        c.bonded = true;
                    }
                    return Ok(());
                }
                Err(err) => {
                    // Usually "PIN or Key Missing" (0x06): the peer forgot
                    // the bond. The failure ends the link on some peers.
                    warn!("stored key for {} rejected ({err}); pairing again", fmt_addr(&addr));
                    if self.conn(handle).is_none() {
                        return Err(err);
                    }
                }
            }
        }
        let bond = self.pair(handle)?;
        if bond.ltk != [0; 16] {
            bonds.retain(|b| b.addr != addr);
            bonds.push(bond);
            save_bonds(&bonds);
            if let Some(c) = self.conn_mut(handle) {
                c.bonded = true;
            }
        }
        Ok(())
    }
}
