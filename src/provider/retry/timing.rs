// The duration arithmetic used by retry::delay. Verus checks the executable
// Rust below with the contracts enabled from the marked comments.

/// Sample a wait in the inclusive range [0, ceiling].
#[rustfmt::skip]
pub(super) fn jitter_nanos(sample: u64, ceiling: u64) -> /* verus (result: verus */ u64 /* verus ) verus */
/* verus
    ensures
        result <= ceiling,
        result as int == (sample as int) % (ceiling as int + 1),
        sample <= ceiling ==> result == sample,
verus */
{
    // A sample already in range needs no reduction. This also covers MAX:
    // every u64 fits, and there is no representable u64 divisor of MAX + 1.
    if sample <= ceiling {
        /* verus
        proof {
            vstd::arithmetic::div_mod::lemma_small_mod(sample as nat, (ceiling as nat + 1) as nat);
        }
        verus */
        return sample;
    }
    sample % (ceiling + 1)
}
