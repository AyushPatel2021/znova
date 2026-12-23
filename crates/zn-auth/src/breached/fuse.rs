//! A 3-wise binary fuse filter with 16-bit fingerprints (Graf and Lemire, 2022), our own code
//! (docs/decisions.md 7.9 "Format: a binary fuse filter, our own").
//!
//! A key is the first 8 bytes of a SHA-1, already uniform; it is mixed with the shard's seed so a
//! failed construction can retry with another seed. Each key maps to three slots, one in each of
//! three consecutive segments, and to a fingerprint; construction peels the keys off slots they
//! hold alone and assigns, in reverse, each key's fingerprint as the XOR of its three slots. A
//! lookup reads the three slots: their XOR with the key's fingerprint is zero for every key built
//! in (no false negative) and for about 1 in 65,536 others.

/// The longest segment a filter uses (2^18 slots), as the reference construction caps it.
pub(crate) const SEGMENT_LENGTH_MAX: u32 = 1 << 18;

/// Seeds tried before a construction gives up (the reference construction's bound).
const SEEDS: u32 = 100;

/// The shape of one shard's filter: `segment_count + 2` segments of `segment_length` slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Params {
    pub segment_length: u32,
    pub segment_count: u32,
}

impl Params {
    /// The shape for `n` keys: the reference construction's segment length and size factor.
    // Float maths on a key count: exact below 2^53, and the result only sizes the arrays (the
    // shape is stored with the filter, never recomputed by a reader).
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(crate) fn for_keys(n: usize) -> Self {
        if n <= 1 {
            return Self {
                segment_length: 4,
                segment_count: 1,
            };
        }
        let size = n as f64;
        let bits = (size.ln() / 3.33_f64.ln() + 2.25).floor().clamp(0.0, 18.0) as u32;
        let segment_length = (1_u32 << bits).min(SEGMENT_LENGTH_MAX);
        let factor = (0.875 + 0.25 * 1_000_000_f64.ln() / size.ln()).max(1.125);
        let capacity = (size * factor).round() as u64;
        let segments = capacity.div_ceil(u64::from(segment_length));
        let segment_count = u32::try_from(segments.saturating_sub(2))
            .unwrap_or(u32::MAX)
            .max(1);
        Self {
            segment_length,
            segment_count,
        }
    }

    /// `Some` when the shape is one a filter can have: a power-of-two segment length up to
    /// [`SEGMENT_LENGTH_MAX`], at least one segment, and every slot index within `u32`.
    pub(crate) fn checked(self) -> Option<Self> {
        let ok = self.segment_length.is_power_of_two()
            && self.segment_length <= SEGMENT_LENGTH_MAX
            && self.segment_count >= 1
            && self.slots().is_some();
        ok.then_some(self)
    }

    /// Slots of the filter: `(segment_count + 2) * segment_length`; `None` beyond `u32`.
    pub(crate) fn slots(self) -> Option<u32> {
        self.segment_count
            .checked_add(2)?
            .checked_mul(self.segment_length)
    }

    /// The three slots and the fingerprint of a mixed key.
    // The products and masks below are taken modulo the widths they are cast to, on purpose.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn place(self, hash: u64) -> ([u32; 3], u16) {
        let span = u64::from(self.segment_count) * u64::from(self.segment_length);
        // Below `span`, so below `u32::MAX` (`slots` checked the whole length fits).
        let h0 = ((u128::from(hash) * u128::from(span)) >> 64) as u32;
        let mask = self.segment_length - 1;
        let h1 = (h0 + self.segment_length) ^ ((hash >> 18) as u32 & mask);
        let h2 = (h0 + 2 * self.segment_length) ^ (hash as u32 & mask);
        ([h0, h1, h2], (hash ^ (hash >> 32)) as u16)
    }
}

/// The key mixed with `seed`: the 64-bit finaliser of `MurmurHash3`.
pub(crate) fn mix(key: u64, seed: u64) -> u64 {
    let mut h = key.wrapping_add(seed);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// The next value of a `SplitMix64` sequence, for seeds.
fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// One shard's filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fuse {
    /// The seed the construction succeeded with (public: it is in the header).
    pub salt: u64,
    pub params: Params,
    pub fingerprints: Vec<u16>,
}

impl Fuse {
    /// Whether `key` may be in the filter (always for a key built in).
    #[cfg(test)]
    pub(crate) fn contains(&self, key: u64) -> bool {
        let (slots, fingerprint) = self.params.place(mix(key, self.salt));
        let at = |i: usize| {
            self.fingerprints
                .get(usize::try_from(slots[i]).unwrap_or(usize::MAX))
                .copied()
                .unwrap_or(0)
        };
        fingerprint ^ at(0) ^ at(1) ^ at(2) == 0
    }
}

/// The work arrays of constructions, kept between shards so a build allocates them once.
#[derive(Debug, Default)]
pub(crate) struct Scratch {
    hashes: Vec<u64>,
    /// Per slot: how many keys hold it (times 4) and, in the low two bits, the XOR of which of
    /// their three slots it is.
    counts: Vec<u8>,
    /// Per slot: the XOR of the mixed keys holding it.
    xors: Vec<u64>,
    alone: Vec<u32>,
    /// Peeled keys in peeling order, and which of its slots each was alone in.
    peeled: Vec<u64>,
    found: Vec<u8>,
}

/// Builds the filter of `keys` (duplicates allowed: they are one entry), trying seeds from a fixed
/// sequence so a build is reproducible; `None` when every seed failed (never seen in practice) or
/// the shape does not fit.
pub(crate) fn build(keys: &[u64], scratch: &mut Scratch) -> Option<Fuse> {
    let params = Params::for_keys(keys.len()).checked()?;
    let len = usize::try_from(params.slots()?).ok()?;
    let mut state = 0x726b_2b9d_438b_9d4d_u64;
    for _ in 0..SEEDS {
        let seed = splitmix(&mut state);
        if let Some(fingerprints) = attempt(keys, seed, params, len, scratch) {
            return Some(Fuse {
                salt: seed,
                params,
                fingerprints,
            });
        }
    }
    None
}

/// The slot index as an array index.
fn at(slot: u32) -> usize {
    usize::try_from(slot).unwrap_or(usize::MAX)
}

/// One construction with `seed`; `None` when the keys do not peel (another seed is tried).
fn attempt(
    keys: &[u64],
    seed: u64,
    params: Params,
    len: usize,
    s: &mut Scratch,
) -> Option<Vec<u16>> {
    // Sorted, the keys fill the arrays front to back (the first slot rises with the hash), and
    // equal keys sit together to be dropped.
    s.hashes.clear();
    s.hashes.extend(keys.iter().map(|&k| mix(k, seed)));
    s.hashes.sort_unstable();
    s.hashes.dedup();
    s.counts.clear();
    s.counts.resize(len, 0);
    s.xors.clear();
    s.xors.resize(len, 0);
    for &hash in &s.hashes {
        let (slots, _) = params.place(hash);
        for (which, slot) in (0_u8..).zip(slots) {
            let count = s.counts.get_mut(at(slot))?;
            // Over 62 keys on one slot: the count would wrap; try another seed.
            if *count >= 0xf8 {
                return None;
            }
            *count = (*count + 4) ^ which;
            *s.xors.get_mut(at(slot))? ^= hash;
        }
    }
    s.alone.clear();
    s.alone.extend(
        (0_u32..)
            .zip(&s.counts)
            .filter(|(_, c)| **c >> 2 == 1)
            .map(|(i, _)| i),
    );
    s.peeled.clear();
    s.found.clear();
    while let Some(slot) = s.alone.pop() {
        let count = *s.counts.get(at(slot))?;
        if count >> 2 != 1 {
            continue;
        }
        let hash = *s.xors.get(at(slot))?;
        let found = count & 3;
        s.peeled.push(hash);
        s.found.push(found);
        let (slots, _) = params.place(hash);
        for (which, other) in (0_u8..).zip(slots) {
            let c = s.counts.get_mut(at(other))?;
            *c = (*c - 4) ^ which;
            *s.xors.get_mut(at(other))? ^= hash;
            if which != found && *c >> 2 == 1 {
                s.alone.push(other);
            }
        }
    }
    if s.peeled.len() != s.hashes.len() {
        return None;
    }
    let mut fingerprints = vec![0_u16; len];
    for (&hash, &found) in s.peeled.iter().zip(&s.found).rev() {
        let (slots, fingerprint) = params.place(hash);
        let mut value = fingerprint;
        for (which, slot) in (0_u8..).zip(slots) {
            if which != found {
                value ^= *fingerprints.get(at(slot))?;
            }
        }
        *fingerprints.get_mut(at(*slots.get(usize::from(found))?))? = value;
    }
    Some(fingerprints)
}
