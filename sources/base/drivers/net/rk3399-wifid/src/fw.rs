//! Firmware and NVRAM download into the dongle's RAM.
//!
//! References: Linux brcmfmac firmware.c (brcmf_fw_nvram_strip and its
//! state machine), sdio.c (brcmf_sdio_download_code_file,
//! brcmf_sdio_download_nvram, brcmf_sdio_download_firmware,
//! brcmf_sdio_buscore_activate).

use log::info;

use crate::backplane::Backplane;
use crate::chip::{self, Chip};

pub const FW_DIR: &str = "/usr/lib/firmware/brcm";
const MAX_NVRAM: usize = 64000;

/// Convert NVRAM text into the NUL-separated `key=value` blob the firmware
/// expects, followed by the length token. Mirrors Linux's parser: comments
/// (`#` to end of line) and lines with invalid keys are dropped, and a
/// final value without a line terminator is dropped too.
pub fn nvram_blob(text: &[u8]) -> Result<Vec<u8>, String> {
    let text = &text[..text.len().min(MAX_NVRAM)];
    let is_nv = |c: u8| (0x20..0x7f).contains(&c) && c != b'#';
    let is_ws = |c: u8| matches!(c, b' ' | b'\r' | b'\n' | b'\t');
    #[derive(PartialEq)]
    enum St {
        Idle,
        Key,
        Value,
        Comment,
    }
    let mut out = Vec::new();
    let mut st = St::Idle;
    let mut entry = 0;
    let mut pos = 0;
    let mut boardrev = false;
    while pos < text.len() {
        let c = text[pos];
        match st {
            St::Idle => {
                if c == b'\n' || c == b'#' {
                    st = St::Comment;
                    continue;
                }
                if is_nv(c) && !is_ws(c) {
                    entry = pos;
                    st = St::Key;
                }
                pos += 1;
            }
            St::Key => {
                if c == b'=' {
                    let key = &text[entry..pos];
                    if key.starts_with(b"RAW1") {
                        st = St::Comment;
                    } else {
                        boardrev |= key == b"boardrev";
                        st = St::Value;
                    }
                } else if !is_nv(c) || c == b' ' {
                    st = St::Comment;
                    continue;
                }
                pos += 1;
            }
            St::Value => {
                if !is_nv(c) {
                    if out.len() + (pos - entry) + 1 >= MAX_NVRAM {
                        break;
                    }
                    out.extend_from_slice(&text[entry..pos]);
                    out.push(0);
                    st = St::Idle;
                    continue;
                }
                pos += 1;
            }
            St::Comment => {
                while pos < text.len() && text[pos] != b'\n' && text[pos] != 0 {
                    pos += 1;
                }
                pos += 1;
                st = St::Idle;
            }
        }
    }
    if out.is_empty() {
        return Err("NVRAM file has no entries".into());
    }
    if !boardrev {
        out.extend_from_slice(b"boardrev=0xff\0");
    }
    let len = out.len();
    let padded = (len + 1).next_multiple_of(4);
    out.resize(padded, 0);
    let words = (padded / 4) as u32;
    let token = (!words << 16) | (words & 0xffff);
    out.extend_from_slice(&token.to_le_bytes());
    Ok(out)
}

/// Write the firmware image and NVRAM into RAM, verify them, and start the
/// CR4. The caller must hold the ALP clock.
pub fn download(bp: &mut Backplane, chip: &Chip, image: &[u8], nvram: &[u8]) -> Result<(), String> {
    if image.len() < 4 || image.len() as u32 > chip.ram_size {
        return Err(format!("firmware size {} does not fit", image.len()));
    }
    let e = |what: &'static str| move |err| format!("{what}: {err:?}");
    let start = std::time::Instant::now();
    let mut img = image.to_vec();
    img.resize(image.len().next_multiple_of(4), 0);
    bp.ram_write(chip.ram_base, &img)
        .map_err(e("firmware write failed"))?;
    let nv_addr = chip.ram_base + chip.ram_size - nvram.len() as u32;
    bp.ram_write(nv_addr, nvram)
        .map_err(e("NVRAM write failed"))?;
    let written = start.elapsed();

    let mut check = vec![0u8; img.len()];
    bp.ram_read(chip.ram_base, &mut check)
        .map_err(e("firmware read-back failed"))?;
    if check != img {
        let at = check
            .iter()
            .zip(&img)
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        return Err(format!("firmware verify failed at offset {at:#x}"));
    }
    let mut check = vec![0u8; nvram.len()];
    bp.ram_read(nv_addr, &mut check)
        .map_err(e("NVRAM read-back failed"))?;
    if check != nvram {
        return Err("NVRAM verify failed".into());
    }
    info!(
        "wrote {} bytes of firmware and {} bytes of NVRAM (at {nv_addr:#x}) in {:?}, verified in {:?}",
        img.len(),
        nvram.len(),
        written,
        start.elapsed() - written
    );

    // Clear the SDIO core's interrupts, put the reset vector at address 0
    // and let the CR4 run.
    let sdio = chip.sdio_core();
    bp.write32(sdio.base + crate::bus::SD_INTSTATUS, 0xffff_ffff)
        .map_err(e("intstatus clear failed"))?;
    let rstvec = u32::from_le_bytes([image[0], image[1], image[2], image[3]]);
    if rstvec != 0 {
        bp.ram_write(0, &rstvec.to_le_bytes())
            .map_err(e("reset vector write failed"))?;
    }
    chip::set_active(bp, chip)?;
    info!("CR4 started (reset vector {rstvec:#010x})");
    Ok(())
}
