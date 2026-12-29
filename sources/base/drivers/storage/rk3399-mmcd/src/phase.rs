//! Coarse sample phase tuning for the RK3399 SD controller.

/// Probe four quarter turns, preferring a passing phase whose neighbours
/// also pass. The caller's read callback performs recovery on error. Leave
/// it with data from the selected phase, or restore phase zero for a
/// retry at default speed. Never assume the card has an MBR signature.
pub fn tune(
    mut select: impl FnMut(u32),
    mut read: impl FnMut() -> bool,
) -> ([bool; 4], Option<u32>) {
    let mut passes = [false; 4];
    for (i, pass) in passes.iter_mut().enumerate() {
        select(90 * i as u32);
        *pass = (0..4).all(|_| read());
    }
    let score = |i: usize| usize::from(passes[(i + 3) % 4]) + usize::from(passes[(i + 1) % 4]);
    if let Some(best) = (0..4)
        .filter(|&i| passes[i])
        .max_by_key(|&i| (score(i), 3 - i))
    {
        let degrees = 90 * best as u32;
        select(degrees);
        if read() {
            return (passes, Some(degrees));
        }
    }
    select(0);
    (passes, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn return_block_from_selected_phase_after_initial_crc_error() {
        let phase = Cell::new(0);
        let mut block = [0u8; 512];
        let mut reads = 0;
        let result = tune(
            |p| phase.set(p),
            || {
                reads += 1;
                block[510..].copy_from_slice(match phase.get() {
                    0 => &[0, 0],
                    180 => &[0x55, 0xaa],
                    _ => &[1, 2],
                });
                phase.get() != 0
            },
        );
        assert_eq!(result, ([false, true, true, true], Some(180)));
        assert_eq!(reads, 14);
        assert_eq!(&block[510..], &[0x55, 0xaa]);
        assert_eq!(phase.get(), 180);
    }

    #[test]
    fn prefer_the_middle_even_across_zero_and_break_ties_consistently() {
        for (phases, expected) in [
            ([true, true, false, true], 0),
            ([true; 4], 0),
            ([false, true, true, false], 90),
            ([false, false, false, true], 270),
        ] {
            let phase = Cell::new(0);
            let result = tune(|p| phase.set(p), || phases[phase.get() as usize / 90]);
            assert_eq!(result, (phases, Some(expected)));
            assert_eq!(phase.get(), expected);
        }
    }

    #[test]
    fn restore_zero_on_no_pass_or_failure_of_the_final_read() {
        for good_reads in [0, 16] {
            let mut calls = 0;
            let mut phase = 360;
            let (_, chosen) = tune(
                |p| phase = p,
                || {
                    calls += 1;
                    calls <= good_reads
                },
            );
            assert_eq!(chosen, None);
            assert_eq!(phase, 0);
            assert_eq!(calls, if good_reads == 0 { 4 } else { 17 });
        }
    }
}
