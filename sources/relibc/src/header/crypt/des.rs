//! Traditional DES-based crypt (a 2-character salt): 25 DES encryptions
//! of a zero block under the password, with the salt perturbing the
//! expansion. Tables from FIPS 46-3; bit numbers are 1-based, MSB first.

use alloc::string::String;

const IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
    37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];
const E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18,
    19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];
const P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];
const PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3,
    60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37,
    29, 21, 13, 5, 28, 20, 12, 4,
];
const PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41,
    52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const S: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12,
        11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1,
        7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1,
        10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15,
        4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5,
        14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9,
        8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2,
        12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1,
        13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15,
        10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
        2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13,
        14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5,
        15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5,
        12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4,
        10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6,
        11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10,
        8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];

const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn permute<const N: usize>(input: &[u8], table: &[u8; N]) -> [u8; N] {
    let mut out = [0; N];
    for (o, &t) in out.iter_mut().zip(table) {
        *o = input[usize::from(t) - 1];
    }
    out
}

/// The 16 round keys of a 64-bit key (one bit per byte; every 8th bit,
/// parity, is unused).
pub fn key_schedule(key_bits: &[u8; 64]) -> [[u8; 48]; 16] {
    let mut cd = permute(key_bits, &PC1);
    let mut subkeys = [[0_u8; 48]; 16];
    for (round, subkey) in subkeys.iter_mut().enumerate() {
        for _ in 0..SHIFTS[round] {
            cd[..28].rotate_left(1);
            cd[28..].rotate_left(1);
        }
        *subkey = permute(&cd, &PC2);
    }
    subkeys
}

/// The expansion table without salt.
pub const EXPANSION: [u8; 48] = E;

/// One DES encryption (or decryption) of a 64-bit block, one bit per byte,
/// with expansion table `e`.
pub fn des_block(
    block: &[u8; 64],
    subkeys: &[[u8; 48]; 16],
    e: &[u8; 48],
    decrypt: bool,
) -> [u8; 64] {
    let lr = permute(block, &IP);
    let (mut l, mut r) = ([0_u8; 32], [0_u8; 32]);
    l.copy_from_slice(&lr[..32]);
    r.copy_from_slice(&lr[32..]);
    for round in 0..16 {
        let subkey = &subkeys[if decrypt { 15 - round } else { round }];
        let mut x = permute(&r, e);
        for (b, k) in x.iter_mut().zip(subkey) {
            *b ^= k;
        }
        let mut f_in = [0_u8; 32];
        for (s, chunk) in x.chunks(6).enumerate() {
            let row = (chunk[0] << 1 | chunk[5]) as usize;
            let col = (chunk[1] << 3 | chunk[2] << 2 | chunk[3] << 1 | chunk[4]) as usize;
            let v = S[s][row * 16 + col];
            for k in 0..4 {
                f_in[s * 4 + k] = (v >> (3 - k)) & 1;
            }
        }
        let f = permute(&f_in, &P);
        let mut new_r = [0_u8; 32];
        for k in 0..32 {
            new_r[k] = l[k] ^ f[k];
        }
        l = r;
        r = new_r;
    }
    // The halves are swapped before the final permutation.
    let mut rl = [0_u8; 64];
    rl[..32].copy_from_slice(&r);
    rl[32..].copy_from_slice(&l);
    permute(&rl, &FP)
}

/// `crypt(key, setting)` for a setting of two salt characters (more are
/// ignored); None for an invalid salt.
pub fn crypt_des(key: &[u8], setting: &str) -> Option<String> {
    let salt = setting.as_bytes().get(..2)?;
    let mut salt_bits = [0_u8; 2];
    for (bits, &c) in salt_bits.iter_mut().zip(salt) {
        *bits = ALPHABET.iter().position(|&a| a == c)? as u8;
    }

    // The key: 7 bits of each of up to 8 characters (the 8th is parity).
    let mut key_bits = [0_u8; 64];
    for (i, &c) in key.iter().take(8).enumerate() {
        for j in 0..7 {
            key_bits[i * 8 + j] = (c >> (6 - j)) & 1;
        }
    }
    let subkeys = key_schedule(&key_bits);

    // The salt swaps expansion entries: bit j of salt character i swaps
    // E[6i + j] and E[6i + j + 24].
    let mut e = E;
    for (i, &bits) in salt_bits.iter().enumerate() {
        for j in 0..6 {
            if bits >> j & 1 != 0 {
                e.swap(6 * i + j, 6 * i + j + 24);
            }
        }
    }

    let mut block = [0_u8; 64];
    for _ in 0..25 {
        block = des_block(&block, &subkeys, &e, false);
    }

    let mut out = String::with_capacity(13);
    out.push(salt[0] as char);
    out.push(salt[1] as char);
    for i in 0..11 {
        let mut c = 0;
        for j in 0..6 {
            c = c << 1 | block.get(6 * i + j).copied().unwrap_or(0);
        }
        out.push(ALPHABET[usize::from(c)] as char);
    }
    Some(out)
}

/// The key of setkey, for encrypt.
static SETKEY: spin::Mutex<[[u8; 48]; 16]> = spin::Mutex::new([[0; 48]; 16]);

/// setkey: `key` is 64 bytes of one bit each (every 8th, parity, is unused).
pub fn set_key(key: &[u8; 64]) {
    let bits = key.map(|b| b & 1);
    *SETKEY.lock() = key_schedule(&bits);
}

/// encrypt: `block` (64 bytes of one bit each) encrypted, or decrypted,
/// in place with the key of setkey.
pub fn encrypt_block(block: &mut [u8; 64], decrypt: bool) {
    let bits = block.map(|b| b & 1);
    *block = des_block(&bits, &SETKEY.lock(), &EXPANSION, decrypt);
}
