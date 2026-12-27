//! ICC_SGI1R_EL1 encoding, independent of privileged instructions.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SgiError {
    InvalidId,
    RangeSelectorUnsupported,
}

pub(crate) fn encode(sgi: u8, target: Option<u64>, rss: bool) -> Result<u64, SgiError> {
    if sgi >= 16 {
        return Err(SgiError::InvalidId);
    }
    let id = u64::from(sgi) << 24;
    let Some(mpidr) = target else {
        return Ok(id | (1 << 40));
    };
    let range = (mpidr >> 4) & 0xf;
    if range != 0 && !rss {
        return Err(SgiError::RangeSelectorUnsupported);
    }
    Ok(id
        | ((mpidr >> 32) & 0xff) << 48
        | range << 44
        | ((mpidr >> 16) & 0xff) << 32
        | ((mpidr >> 8) & 0xff) << 16
        | (1 << (mpidr & 0xf)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_pinebook_clusters_and_ignores_mpidr_flags() {
        assert_eq!(encode(0, Some(0x8000_0003), false), Ok(1 << 3));
        assert_eq!(
            encode(1, Some(0x8000_0101), false),
            Ok((1 << 24) | (1 << 16) | 2)
        );
    }

    #[test]
    fn retains_all_affinity_levels_and_range_selector() {
        let mpidr = 0x12_0034_5621;
        assert_eq!(
            encode(15, Some(mpidr), true),
            Ok(0x12 << 48 | 2 << 44 | 0x34 << 32 | 15 << 24 | 0x56 << 16 | 2)
        );
        assert_eq!(
            encode(0, Some(mpidr), false),
            Err(SgiError::RangeSelectorUnsupported)
        );
    }

    #[test]
    fn broadcasts_other_cpus_and_rejects_invalid_sgi() {
        assert_eq!(encode(1, None, false), Ok((1 << 40) | (1 << 24)));
        assert_eq!(encode(16, Some(0), true), Err(SgiError::InvalidId));
    }
}
