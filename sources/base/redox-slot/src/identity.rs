//! Tie automatic slot selection to the ESP that supplied the boot environment.
//! A/B state is rewritten on every trial. Keep the stable disk identity in
//! redox/env so it survives a slot install and older bootloader state writers.

pub const KEY: &str = "REDOX_SLOT_DISK";
pub type Id = u128;

pub fn parse(value: &str) -> Result<Id, &'static str> {
    if value.len() == 32 && value.bytes().all(|c| c.is_ascii_hexdigit()) {
        if let Ok(id) = Id::from_str_radix(value, 16) {
            if id != 0 {
                return Ok(id);
            }
        }
    }
    Err("invalid REDOX_SLOT_DISK identifier")
}

pub fn from_env(bytes: &[u8]) -> Result<Option<Id>, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid boot environment")?;
    let mut id = None;
    for line in text.lines() {
        if let Some((KEY, value)) = line.trim().split_once('=') {
            if id.is_some() {
                return Err("duplicate REDOX_SLOT_DISK identifier");
            }
            id = Some(parse(value)?);
        }
    }
    Ok(id)
}

/// Keep unrelated overrides, consume the one-shot migration request and
/// assign a stable ID only when there isn't already one.
pub fn migrated_env(bytes: &[u8], new_id: Id) -> Result<Vec<u8>, &'static str> {
    let id = from_env(bytes)?.unwrap_or(new_id);
    if id == 0 {
        return Err("empty disk ID");
    }
    let mut result = Vec::new();
    for line in std::str::from_utf8(bytes).unwrap().lines() {
        if !matches!(
            line.trim().split_once('='),
            Some(("REDOX_AB_MIGRATE" | KEY, _))
        ) {
            result.extend_from_slice(line.as_bytes());
            result.push(b'\n');
        }
    }
    result.extend_from_slice(format!("{KEY}={id:032x}\n").as_bytes());
    Ok(result)
}

#[derive(Clone, Copy)]
pub enum Target {
    /// Running outside A/B. Only accept a single slot disk.
    Any,
    /// A boot from a tagged ESP must never fall back to a different disk.
    /// An older installation without a tag can select one untagged ESP.
    Boot(Option<Id>),
}

impl Target {
    pub fn matches(self, disk: Option<Id>) -> bool {
        match self {
            Self::Any => true,
            Self::Boot(wanted) => disk == wanted,
        }
    }

    pub fn select<T>(
        self,
        candidates: impl IntoIterator<Item = (T, Option<Id>)>,
    ) -> Result<T, &'static str> {
        let mut matching = candidates.into_iter().filter(|(_, id)| self.matches(*id));
        let (disk, _) = matching.next().ok_or("no matching A/B disk found")?;
        if matching.next().is_some() {
            return Err("ambiguous A/B disks, specify --disk");
        }
        Ok(disk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_and_legacy_disks_are_independent_of_discovery_order() {
        let mut disks = [("emmc", None), ("sd", Some(2)), ("usb", Some(3))];
        for _ in 0..2 {
            assert_eq!(Target::Boot(Some(2)).select(disks), Ok("sd"));
            assert_eq!(Target::Boot(None).select(disks), Ok("emmc"));
            assert!(Target::Boot(Some(4)).select(disks).is_err());
            assert!(Target::Any.select(disks).is_err());
            disks.reverse();
        }
        assert_eq!(Target::Any.select([disks[0]]), Ok("emmc"));
        for id in [None, Some(2)] {
            assert!(Target::Boot(id).select([(1, id), (2, id)]).is_err());
        }
    }

    #[test]
    fn preserve_an_existing_tag_and_other_environment_entries() {
        let raw = b"# test\nREDOX_AB_MIGRATE=1\r\nEXTRA=a=b";
        let tagged = migrated_env(raw, 0xabcd).unwrap();
        assert_eq!(from_env(&tagged), Ok(Some(0xabcd)));
        assert_eq!(migrated_env(&tagged, 999).unwrap(), tagged);
        assert_eq!(
            tagged,
            b"# test\nEXTRA=a=b\nREDOX_SLOT_DISK=0000000000000000000000000000abcd\n"
        );
        assert_eq!(from_env(b"#REDOX_SLOT_DISK=no\n"), Ok(None));
        assert!(from_env(&[tagged.as_slice(), &tagged].concat()).is_err());
    }

    #[test]
    fn malformed_markers_never_become_legacy_ids() {
        for bad in [
            "",
            "a",
            "00000000000000000000000000000000",
            "0000000000000000000000000000000g",
            "+0000000000000000000000000000001",
        ] {
            assert!(from_env(format!("{KEY}={bad}").as_bytes()).is_err());
        }
        assert!(migrated_env(b"", 0).is_err());
        assert!(migrated_env(b"\xff", 12).is_err());
    }
}
