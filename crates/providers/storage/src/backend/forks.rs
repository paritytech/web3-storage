// SPDX-License-Identifier: Apache-2.0

//! The MMRs a bucket holds, the current one and its forks, and how a commit
//! appends to one of them ("Commit" in the implementation design).
//!
//! A commit appends to the MMR of its `base`. When `base` is not the current
//! commitment, the result is a fork of it: the result becomes the current
//! MMR, and the previous current MMR becomes a [`Fork`]. Every MMR of the
//! bucket keeps all its leaves, so the provider can prove every commitment
//! it signed.
//!
//! Only the MMRs at the current MMR's `start_seq` take commits. They share
//! leaves only by a common prefix. Each leaf of a shared prefix adds its
//! references once: the current MMR counts all its leaves, and
//! [`Fork::own_from`] excludes the prefix a fork shares with an MMR that
//! counts it. The current `start_seq` never decreases, so an MMR at an
//! earlier `start_seq` takes no commits again.

use super::types::{BucketState, Fork};
use crate::error::Error;
use sp_core::H256;
use storage_primitives::{
    mmr::{self, bag_peaks},
    Commitment, MmrLeaf,
};

/// One MMR of a bucket.
struct Mmr<'a> {
    start_seq: u64,
    leaves: &'a [MmrLeaf],
    peaks: &'a [H256],
}

impl Mmr<'_> {
    /// The peaks of the MMR over the first `commitment.leaf_count` leaves, if
    /// that MMR has `commitment`.
    fn prefix_peaks(&self, commitment: &Commitment) -> Result<Option<Vec<H256>>, Error> {
        let Ok(len) = usize::try_from(commitment.leaf_count) else {
            return Ok(None);
        };
        if commitment.start_seq != self.start_seq || len > self.leaves.len() {
            return Ok(None);
        }
        let peaks = if len == self.leaves.len() {
            self.peaks.to_vec()
        } else {
            peaks_over(&self.leaves[..len])?
        };
        Ok((bag_peaks(&peaks) == commitment.mmr_root).then_some(peaks))
    }
}

impl<'a> From<&'a Fork> for Mmr<'a> {
    fn from(fork: &'a Fork) -> Self {
        Mmr {
            start_seq: fork.start_seq,
            leaves: &fork.leaves,
            peaks: &fork.peaks,
        }
    }
}

/// Every MMR of `bucket` that takes commits, the current one first.
fn mmrs(bucket: &BucketState) -> impl Iterator<Item = Mmr<'_>> {
    std::iter::once(Mmr {
        start_seq: bucket.start_seq,
        leaves: &bucket.leaves,
        peaks: &bucket.peaks,
    })
    .chain(bucket.forks.iter().map(Mmr::from))
}

/// The peaks, left to right, of the MMR over `leaves`.
fn peaks_over(leaves: &[MmrLeaf]) -> Result<Vec<H256>, Error> {
    let mut peaks = Vec::new();
    for (count, leaf) in (0u64..).zip(leaves) {
        mmr::append(&mut peaks, count, leaf)?;
    }
    Ok(peaks)
}

/// Number of leading leaves `a` and `b` have in common.
fn common_prefix(a: &[MmrLeaf], b: &[MmrLeaf]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// The peaks of `commitment`, from the first MMR of `bucket` it is a prefix
/// of. `None` if no MMR of the bucket has it.
pub(super) fn peaks_of(
    bucket: &BucketState,
    commitment: &Commitment,
) -> Result<Option<Vec<H256>>, Error> {
    for mmr in mmrs(bucket) {
        if let Some(peaks) = mmr.prefix_peaks(commitment)? {
            return Ok(Some(peaks));
        }
    }
    Ok(None)
}

/// The leaves of `commitment`, from the first fork of `bucket` it is a
/// prefix of, the forks a condemned bucket stashed included.
pub(super) fn fork_leaves_of<'a>(
    bucket: &'a BucketState,
    commitment: &Commitment,
) -> Result<Option<&'a [MmrLeaf]>, Error> {
    let stashed = bucket.pruned.iter().flat_map(|range| &range.forks);
    for fork in bucket.forks.iter().chain(stashed) {
        if Mmr::from(fork).prefix_peaks(commitment)?.is_some() {
            return Ok(Some(&fork.leaves[..commitment.leaf_count as usize]));
        }
    }
    Ok(None)
}

/// Where a commit's base is: the first `len` leaves of an MMR of the bucket.
struct Base {
    /// `None`: the current MMR, `Some(i)`: fork `i`. `len` is 0 for the
    /// empty MMR at the snapshot's `start_seq`.
    fork: Option<usize>,
    len: usize,
    peaks: Vec<H256>,
}

/// Find `base` among the MMRs that take commits: the MMRs at the current
/// `start_seq`, and the empty MMR at `snapshot.start_seq` unless that is
/// below the current `start_seq`.
fn find_base(
    bucket: &BucketState,
    base: &Commitment,
    snapshot: &Commitment,
) -> Result<Option<Base>, Error> {
    let at_current_start = std::iter::once(None)
        .chain((0..bucket.forks.len()).map(Some))
        .zip(mmrs(bucket))
        .filter(|(_, mmr)| mmr.start_seq == bucket.start_seq);
    for (fork, mmr) in at_current_start {
        if let Some(peaks) = mmr.prefix_peaks(base)? {
            let len = base.leaf_count as usize;
            return Ok(Some(Base { fork, len, peaks }));
        }
    }
    let catch_up =
        *base == Commitment::empty(snapshot.start_seq) && snapshot.start_seq >= bucket.start_seq;
    Ok(catch_up.then(|| Base {
        fork: None,
        len: 0,
        peaks: Vec::new(),
    }))
}

/// Fails with [`Error::UnknownBase`] unless `bucket` holds an MMR at the
/// current `start_seq` that `base` is a prefix of, or `base` is the empty MMR
/// at the snapshot's `start_seq` (see [`append`]).
pub(super) fn check_base(
    bucket: &BucketState,
    base: &Commitment,
    snapshot: &Commitment,
) -> Result<(), Error> {
    find_base(bucket, base, snapshot)?
        .map(|_| ())
        .ok_or(Error::UnknownBase)
}

/// Append `leaves` to the MMR of `base` and return the resulting commitment,
/// and the index of the first of `leaves` that adds references to its tree.
/// The leaves before it are already counted at their position by an MMR of
/// the bucket. `None` if `bucket` did not change: an MMR of the bucket has
/// the result as a prefix.
///
/// - [`Error::UnknownBase`] unless `base` is a prefix of an MMR at the
///   current `start_seq`, or the empty MMR at `snapshot.start_seq`, which
///   lets a provider without the bucket's history rebuild the snapshot's MMR
///   over several commits. The empty MMR below the current `start_seq` is
///   unknown: the provider applied a deletion the chain has not
///   checkpointed yet.
/// - [`Error::BaseSuperseded`] unless the result has `snapshot.start_seq`,
///   and either has `snapshot`'s MMR as a prefix, or is shorter than
///   `snapshot` while no MMR of the bucket has `snapshot`'s MMR as a prefix.
pub(super) fn append(
    bucket: &mut BucketState,
    base: &Commitment,
    leaves: Vec<MmrLeaf>,
    snapshot: &Commitment,
) -> Result<(Commitment, Option<usize>), Error> {
    let Base { fork, len, peaks } = find_base(bucket, base, snapshot)?.ok_or(Error::UnknownBase)?;
    let base_leaves: &[MmrLeaf] = match fork {
        None if len == 0 => &[],
        None => &bucket.leaves[..len],
        Some(index) => &bucket.forks[index].leaves[..len],
    };

    let mut result = base_leaves.to_vec();
    result.extend(leaves);
    check_snapshot(bucket, base.start_seq, &result, len, &peaks, snapshot)?;

    let mut result_peaks = peaks;
    for (count, leaf) in (len as u64..).zip(&result[len..]) {
        mmr::append(&mut result_peaks, count, leaf)?;
    }
    let commitment = Commitment {
        mmr_root: bag_peaks(&result_peaks),
        start_seq: base.start_seq,
        leaf_count: result.len() as u64,
    };

    // The longest prefix of the result that an MMR of the bucket holds. Its
    // leaves already add their references.
    let held = mmrs(bucket)
        .filter(|mmr| mmr.start_seq == base.start_seq)
        .map(|mmr| common_prefix(mmr.leaves, &result))
        .max()
        .unwrap_or(0);
    if held == result.len() {
        return Ok((commitment, None));
    }

    let appends_to_current =
        fork.is_none() && base.start_seq == bucket.start_seq && len == bucket.leaves.len();
    if !appends_to_current {
        let previous = Fork {
            start_seq: bucket.start_seq,
            leaves: std::mem::take(&mut bucket.leaves),
            peaks: std::mem::take(&mut bucket.peaks),
            own_from: 0,
        };
        bucket.forks.push(previous);
    }
    // The result counts all its leaves: every fork stops counting the leaves
    // it shares with the result.
    for fork in &mut bucket.forks {
        if fork.start_seq == base.start_seq {
            let shared = common_prefix(&fork.leaves, &result) as u64;
            fork.own_from = fork.own_from.max(shared);
        }
    }
    // A fork that counts no leaf is a prefix of the result.
    bucket
        .forks
        .retain(|fork| fork.own_from < fork.leaves.len() as u64);
    bucket.start_seq = base.start_seq;
    bucket.leaves = result;
    bucket.peaks = result_peaks;
    bucket.mmr_root = commitment.mmr_root;
    Ok((commitment, Some(held.saturating_sub(len))))
}

/// The checks of [`Error::BaseSuperseded`] in [`append`]. `result` is the
/// result's leaves, the first `base_len` from the base with `base_peaks`.
fn check_snapshot(
    bucket: &BucketState,
    start_seq: u64,
    result: &[MmrLeaf],
    base_len: usize,
    base_peaks: &[H256],
    snapshot: &Commitment,
) -> Result<(), Error> {
    if start_seq != snapshot.start_seq {
        return Err(Error::BaseSuperseded);
    }
    let Ok(snapshot_len) = usize::try_from(snapshot.leaf_count) else {
        return Err(Error::BaseSuperseded);
    };
    let extends_snapshot = if snapshot_len > result.len() {
        peaks_of(bucket, snapshot)?.is_none()
    } else if snapshot_len >= base_len {
        let mut peaks = base_peaks.to_vec();
        for (count, leaf) in (base_len as u64..).zip(&result[base_len..snapshot_len]) {
            mmr::append(&mut peaks, count, leaf)?;
        }
        bag_peaks(&peaks) == snapshot.mmr_root
    } else {
        bag_peaks(&peaks_over(&result[..snapshot_len])?) == snapshot.mmr_root
    };
    if extends_snapshot {
        Ok(())
    } else {
        Err(Error::BaseSuperseded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use storage_primitives::LEAF_VERSION;

    fn leaf(byte: u8) -> MmrLeaf {
        MmrLeaf {
            leaf_version: LEAF_VERSION,
            data_root: H256::repeat_byte(byte),
            data_size: 1,
        }
    }

    fn leaves(bytes: &[u8]) -> Vec<MmrLeaf> {
        bytes.iter().copied().map(leaf).collect()
    }

    fn commitment_of(start_seq: u64, leaves: &[MmrLeaf]) -> Commitment {
        Commitment {
            mmr_root: bag_peaks(&peaks_over(leaves).unwrap()),
            start_seq,
            leaf_count: leaves.len() as u64,
        }
    }

    fn empty_snapshot() -> Commitment {
        Commitment::empty(0)
    }

    /// A bucket whose current MMR has `current` at `start_seq` 0.
    fn bucket_with(current: &[u8]) -> BucketState {
        let mut bucket = BucketState::new(u64::MAX);
        let (root, peaks) = mmr::peaks(&leaves(current)).unwrap();
        bucket.leaves = leaves(current);
        bucket.peaks = peaks;
        bucket.mmr_root = root;
        bucket
    }

    fn commit(
        bucket: &mut BucketState,
        base: &[u8],
        new: &[u8],
        snapshot: &Commitment,
    ) -> Result<(Commitment, Option<usize>), Error> {
        append(
            bucket,
            &commitment_of(0, &leaves(base)),
            leaves(new),
            snapshot,
        )
    }

    /// Number of leaves whose references the bucket counts: all leaves of
    /// the current MMR, and a fork's from `own_from` on.
    fn counted(bucket: &BucketState) -> u64 {
        let forks: u64 = bucket
            .forks
            .iter()
            .map(|fork| fork.leaves.len() as u64 - fork.own_from)
            .sum();
        bucket.leaf_count() + forks
    }

    /// References each data root has: one per leaf of the current MMR, and per
    /// leaf of a fork from `own_from` on.
    fn counted_by_root(bucket: &BucketState) -> HashMap<H256, u64> {
        let mut counted = HashMap::new();
        let forks = bucket
            .forks
            .iter()
            .flat_map(|fork| &fork.leaves[fork.own_from as usize..]);
        for leaf in bucket.leaves.iter().chain(forks) {
            *counted.entry(leaf.data_root).or_default() += 1;
        }
        counted
    }

    /// Add the references [`append`] reports for `new` to `references`.
    fn add_references(references: &mut HashMap<H256, u64>, new: &[u8], new_from: Option<usize>) {
        for leaf in leaves(new).iter().skip(new_from.unwrap_or(new.len())) {
            *references.entry(leaf.data_root).or_default() += 1;
        }
    }

    #[test]
    fn a_commit_on_the_current_commitment_appends_to_the_current_mmr() {
        let mut bucket = bucket_with(&[1, 2]);

        let (commitment, new_from) = commit(&mut bucket, &[1, 2], &[3], &empty_snapshot()).unwrap();

        assert_eq!(new_from, Some(0));
        assert_eq!(commitment, commitment_of(0, &leaves(&[1, 2, 3])));
        assert_eq!(bucket.leaves, leaves(&[1, 2, 3]));
        assert!(bucket.forks.is_empty());
    }

    #[test]
    fn a_commit_on_an_earlier_commitment_makes_a_fork() {
        let mut bucket = bucket_with(&[1, 2, 3]);

        let (commitment, _) = commit(&mut bucket, &[1], &[4, 5], &empty_snapshot()).unwrap();

        assert_eq!(commitment, commitment_of(0, &leaves(&[1, 4, 5])));
        assert_eq!(bucket.leaves, leaves(&[1, 4, 5]));
        assert_eq!(bucket.mmr_root, commitment.mmr_root);
        assert_eq!(bucket.forks.len(), 1);
        assert_eq!(bucket.forks[0].leaves, leaves(&[1, 2, 3]));
        assert_eq!(bucket.forks[0].own_from, 1);
        // Both commitments stay provable.
        assert!(peaks_of(&bucket, &commitment_of(0, &leaves(&[1, 2, 3])))
            .unwrap()
            .is_some());
        assert!(peaks_of(&bucket, &commitment).unwrap().is_some());
    }

    #[test]
    fn a_commit_on_a_fork_makes_the_fork_current_and_counts_each_leaf_once() {
        let mut bucket = bucket_with(&[1, 2, 3]);
        commit(&mut bucket, &[1], &[4, 5], &empty_snapshot()).unwrap();
        // A fork of the fork.
        commit(&mut bucket, &[1, 4], &[6], &empty_snapshot()).unwrap();
        assert_eq!(counted(&bucket), 3 + 2 + 1);

        // Extending [1, 2, 3] again absorbs that fork into the current MMR.
        commit(&mut bucket, &[1, 2, 3], &[7], &empty_snapshot()).unwrap();

        assert_eq!(bucket.leaves, leaves(&[1, 2, 3, 7]));
        let forks: Vec<_> = bucket
            .forks
            .iter()
            .map(|fork| fork.leaves.clone())
            .collect();
        assert_eq!(forks.len(), 2);
        assert!(forks.contains(&leaves(&[1, 4, 5])));
        assert!(forks.contains(&leaves(&[1, 4, 6])));
        assert_eq!(counted(&bucket), 3 + 2 + 1 + 1);
    }

    #[test]
    fn a_leaf_another_mmr_holds_at_its_position_adds_no_references() {
        let mut bucket = bucket_with(&[1, 2, 3]);
        let mut references = counted_by_root(&bucket);

        // The current MMR holds [1, 2]: only 4 adds references.
        let (_, new_from) = commit(&mut bucket, &[1], &[2, 4], &empty_snapshot()).unwrap();
        assert_eq!(new_from, Some(1));
        add_references(&mut references, &[2, 4], new_from);
        assert_eq!(counted_by_root(&bucket), references);

        // A commit on the shared prefix [1, 2] counts it once.
        let (_, new_from) = commit(&mut bucket, &[1, 2], &[5], &empty_snapshot()).unwrap();
        add_references(&mut references, &[5], new_from);
        assert_eq!(counted_by_root(&bucket), references);
    }

    #[test]
    fn random_commits_count_each_reference_once() {
        let mut bucket = bucket_with(&[]);
        let mut references = HashMap::new();
        let mut seed = 7u64;
        let mut next = |below: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        for _ in 0..500 {
            let start_seq = bucket.start_seq;
            let mmrs: Vec<Vec<MmrLeaf>> = mmrs(&bucket)
                .filter(|mmr| mmr.start_seq == start_seq)
                .map(|mmr| mmr.leaves.to_vec())
                .collect();
            let mmr = &mmrs[next(mmrs.len() as u64) as usize];
            let prefix = &mmr[..next(mmr.len() as u64 + 1) as usize];
            let mut base = commitment_of(start_seq, prefix);
            let mut new: Vec<u8> = (0..next(3)).map(|_| next(3) as u8 + 1).collect();
            // Now and then a catch-up from the empty MMR at a later
            // `start_seq`, which leaves the other MMRs at an older one.
            if next(10) == 0 {
                base = Commitment::empty(start_seq + 1 + next(3));
                new.push(next(3) as u8 + 1);
            }

            let snapshot = Commitment::empty(base.start_seq);
            let (commitment, new_from) =
                append(&mut bucket, &base, leaves(&new), &snapshot).unwrap();

            add_references(&mut references, &new, new_from);
            assert_eq!(counted_by_root(&bucket), references);
            assert!(peaks_of(&bucket, &commitment).unwrap().is_some());
        }
    }

    #[test]
    fn a_result_the_bucket_holds_changes_nothing() {
        let mut bucket = bucket_with(&[1, 2, 3]);
        let before = bucket.clone();

        // A retry of a commit whose response was lost.
        let (commitment, new_from) = commit(&mut bucket, &[1], &[2], &empty_snapshot()).unwrap();

        assert_eq!(new_from, None);
        assert_eq!(commitment, commitment_of(0, &leaves(&[1, 2])));
        assert_eq!(bucket, before);
    }

    #[test]
    fn a_base_the_bucket_does_not_hold_is_unknown() {
        let mut bucket = bucket_with(&[1, 2]);

        let result = commit(&mut bucket, &[9], &[3], &empty_snapshot());

        assert!(matches!(result, Err(Error::UnknownBase)));
        assert!(matches!(
            check_base(&bucket, &commitment_of(0, &leaves(&[9])), &empty_snapshot()),
            Err(Error::UnknownBase)
        ));
    }

    #[test]
    fn a_result_that_does_not_extend_the_snapshot_is_superseded() {
        let mut bucket = bucket_with(&[1, 2]);
        commit(&mut bucket, &[1], &[3], &empty_snapshot()).unwrap();
        let snapshot = commitment_of(0, &leaves(&[1, 2]));

        // [1, 3, 4] has as many leaves as the snapshot, but not its MMR.
        let result = commit(&mut bucket, &[1, 3], &[4], &snapshot);
        assert!(matches!(result, Err(Error::BaseSuperseded)));

        // The bucket stores the snapshot, so a shorter result is superseded.
        let result = commit(&mut bucket, &[], &[1], &snapshot);
        assert!(matches!(result, Err(Error::BaseSuperseded)));

        // Another `start_seq`.
        let mut other = bucket_with(&[]);
        let result = append(
            &mut other,
            &Commitment::empty(0),
            leaves(&[1]),
            &Commitment::empty(5),
        );
        assert!(matches!(result, Err(Error::BaseSuperseded)));

        let (commitment, _) = commit(&mut bucket, &[1, 2], &[5], &snapshot).unwrap();
        assert_eq!(commitment, commitment_of(0, &leaves(&[1, 2, 5])));
    }

    #[test]
    fn a_base_longer_than_the_snapshot_must_have_the_snapshot_as_prefix() {
        let mut bucket = bucket_with(&[1, 2, 3]);
        commit(&mut bucket, &[1], &[5, 6], &empty_snapshot()).unwrap();
        let snapshot = commitment_of(0, &leaves(&[1, 2]));

        let result = commit(&mut bucket, &[1, 5, 6], &[7], &snapshot);
        assert!(matches!(result, Err(Error::BaseSuperseded)));

        let (commitment, _) = commit(&mut bucket, &[1, 2, 3], &[7], &snapshot).unwrap();
        assert_eq!(commitment, commitment_of(0, &leaves(&[1, 2, 3, 7])));
    }

    #[test]
    fn a_provider_without_the_snapshot_catches_up_from_the_empty_mmr() {
        let snapshot = commitment_of(10, &leaves(&[1, 2, 3]));
        let mut bucket = bucket_with(&[]);

        // Shorter than the snapshot: accepted while the bucket does not
        // store the snapshot.
        let first = append(
            &mut bucket,
            &Commitment::empty(10),
            leaves(&[1, 2]),
            &snapshot,
        )
        .unwrap()
        .0;
        let (last, _) = append(&mut bucket, &first, leaves(&[3, 4]), &snapshot).unwrap();

        assert_eq!(last, commitment_of(10, &leaves(&[1, 2, 3, 4])));
        assert_eq!(bucket.start_seq, 10);
        // Now the bucket stores the snapshot, so the empty base no longer
        // gives a shorter result.
        let result = append(&mut bucket, &Commitment::empty(10), leaves(&[1]), &snapshot);
        assert!(matches!(result, Err(Error::BaseSuperseded)));
    }

    #[test]
    fn the_empty_mmr_below_the_current_start_seq_is_unknown() {
        let mut bucket = bucket_with(&[1, 2]);
        bucket.start_seq = 5;

        let result = append(
            &mut bucket,
            &Commitment::empty(0),
            leaves(&[1]),
            &Commitment::empty(0),
        );

        assert!(matches!(result, Err(Error::UnknownBase)));
    }

    #[test]
    fn fork_leaves_are_found_by_commitment() {
        let mut bucket = bucket_with(&[1, 2, 3]);
        commit(&mut bucket, &[1], &[4], &empty_snapshot()).unwrap();

        let found = fork_leaves_of(&bucket, &commitment_of(0, &leaves(&[1, 2]))).unwrap();

        assert_eq!(found, Some(&leaves(&[1, 2])[..]));
        assert_eq!(
            fork_leaves_of(&bucket, &commitment_of(0, &leaves(&[2]))).unwrap(),
            None
        );
    }
}
