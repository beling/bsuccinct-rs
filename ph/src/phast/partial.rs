//! [`Partial`] – map-or-bump function based on PHast.

use dyn_size_of::GetSize;
use voracious_radix_sort::RadixSort;

use crate::{phast::{Conf, SeedChooser, SeedChooserConf, SeedChooserCore, SeedOnlyCore, builder::{BuildConf, W1BuildConf, build_mt, build_st, build_w1_mt, build_w1_st}, conf::{Core, CoreConf}, evaluator::BucketEvaluator, function::SeedEx, seed_chooser::SeedChooserW1}, seeds::SeedSize};
use std::hash::{BuildHasher, Hash, RandomState};

/// Map-or-bump function that assigns different numbers to some keys and `None` to other.
/// 
/// Can be used with any seed chooser (which specify a particular PHast variant):
/// [`ShiftOnlyWrapped`](crate::phast::ShiftOnlyWrapped), [`ShiftSeedWrapped`](crate::phast::ShiftSeedWrapped), [`SeedOnly`](crate::phast::SeedOnly), [`SeedOnlyK`](crate::phast::SeedOnlyK).
/// 
/// See:
/// Piotr Beling, Peter Sanders, *PHast - Perfect Hashing made fast*, 2025, <https://arxiv.org/abs/2504.17918>
pub struct Partial<C, SS, SCC = SeedOnlyCore, S = RandomState> where C: Core, SS: SeedSize {
    /// Seeds and core of the (only) level.
    seeds: SeedEx<SS::VecElement, C>,
    /// Hasher used to hash keys.
    hasher: S,
    /// Core of the seed chooser used at evaluation time.
    seed_chooser: SCC,
    /// Seed size (number of bits per seed).
    seed_size: SS,
}

impl<C: Core, SC, SS: SeedSize, S> GetSize for Partial<C, SS, SC, S> {
    fn size_bytes_dyn(&self) -> usize { self.seeds.size_bytes_dyn() }
    fn size_bytes_content_dyn(&self) -> usize { self.seeds.size_bytes_content_dyn() }
    const USES_DYN_MEM: bool = true;
}

impl<C: Core, SS: SeedSize, SCC: SeedChooserCore> Partial<C, SS, SCC, ()> {
    /// Constructs [`Partial`] from given key `hashes`, using a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_bps_core_sc_u<SC>(hashes: &mut [u64], seed_size: SS, core: C, seed_chooser: SC, loading_factor_1000: u16) -> (Self, usize)
        where SC: SeedChooserConf<Core = SCC>
    {
        let (bucket_evaluator, seed_chooser) = seed_chooser.evaluators(seed_size.into(), core.slice_len(), loading_factor_1000);
        let (f, build_conf) = Self::build_st(hashes, seed_size, core, (), seed_chooser, bucket_evaluator);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }   // TODO should be private

    /// Constructs [`Partial`] from given key `hashes`, using up to `threads_num` threads.
    /// Returns the function and the number of keys (hashes) without assigned values.
    fn with_hashes_bps_core_bs_threads_sc_u<SC>(hashes: &mut [u64], seed_size: SS, core: C, threads_num: usize, seed_chooser: SC, loading_factor_1000: u16) -> (Self, usize)
        where SC: SeedChooserConf<Core = SCC>
    {
        let (bucket_evaluator, seed_chooser) = seed_chooser.evaluators(seed_size.into(), core.slice_len(), loading_factor_1000);
        let (f, build_conf) = Self::build_mt(hashes, seed_size, core, threads_num, (), seed_chooser, bucket_evaluator);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }


    /// Constructs [`Partial`] from given key `hashes`, using a single thread.
    fn with_hashes_bps_core_sc<SC>(hashes: &mut [u64], seed_size: SS, core: C, seed_chooser: SC, loading_factor_1000: u16) -> Self
        where SC: SeedChooserConf<Core = SCC>
    {
        let (bucket_evaluator, seed_chooser) = seed_chooser.evaluators(seed_size.into(), core.slice_len(), loading_factor_1000);
        Self::build_st(hashes, seed_size, core, (), seed_chooser, bucket_evaluator).0
    }

    /// Constructs [`Partial`] from given key `hashes`, using up to `threads_num` threads.
    fn with_hashes_bps_core_bs_threads_sc<SC>(hashes: &mut [u64], seed_size: SS, core: C, threads_num: usize, seed_chooser: SC, loading_factor_1000: u16) -> Self
        where SC: SeedChooserConf<Core = SCC>
    {
        let (bucket_evaluator, seed_chooser) = seed_chooser.evaluators(seed_size.into(), core.slice_len(), loading_factor_1000);
        Self::build_mt(hashes, seed_size, core, threads_num, (), seed_chooser, bucket_evaluator).0
    }


    /// Constructs [`Partial`] from given key `hashes` using the W=1 construction and a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_bps_core_w1_sc_u<SC>(hashes: &mut [u64], seed_size: SS, core: C, seed_chooser: SC, loading_factor_1000: u16) -> (Self, usize)
        where SC: SeedChooserConf<Core = SCC>
    {
        let seed_chooser = seed_chooser.seed_chooser_w1(seed_size.into(), core.slice_len(), loading_factor_1000);
        let (f, build_conf) = Self::build_w1_st(hashes, seed_size, core, (), seed_chooser);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }

    /// Constructs [`Partial`] from given key `hashes` using the W=1 construction and up to `threads_num` threads.
    /// Returns the function and the number of keys (hashes) without assigned values.
    fn with_hashes_bps_core_w1_threads_sc_u<SC>(hashes: &mut [u64], seed_size: SS, core: C, threads_num: usize, seed_chooser: SC, loading_factor_1000: u16) -> (Self, usize)
        where SC: SeedChooserConf<Core = SCC>
    {
        let seed_chooser = seed_chooser.seed_chooser_w1(seed_size.into(), core.slice_len(), loading_factor_1000);
        let (f, build_conf) = Self::build_w1_mt(hashes, seed_size, core, threads_num, (), seed_chooser);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }

    /// Constructs [`Partial`] from given key `hashes` using the W=1 construction and a single thread.
    fn with_hashes_bps_core_w1_sc<SC>(hashes: &mut [u64], seed_size: SS, core: C, seed_chooser: SC, loading_factor_1000: u16) -> Self
        where SC: SeedChooserConf<Core = SCC>
    {
        let seed_chooser = seed_chooser.seed_chooser_w1(seed_size.into(), core.slice_len(), loading_factor_1000);
        Self::build_w1_st(hashes, seed_size, core, (), seed_chooser).0
    }

    /// Constructs [`Partial`] from given key `hashes` using the W=1 construction and up to `threads_num` threads.
    fn with_hashes_bps_core_w1_threads_sc<SC>(hashes: &mut [u64], seed_size: SS, core: C, threads_num: usize, seed_chooser: SC, loading_factor_1000: u16) -> Self
        where SC: SeedChooserConf<Core = SCC>
    {
        let seed_chooser = seed_chooser.seed_chooser_w1(seed_size.into(), core.slice_len(), loading_factor_1000);
        Self::build_w1_mt(hashes, seed_size, core, threads_num, (), seed_chooser).0
    }


    /// Constructs [`Partial`] from given key `hashes` and configuration, using a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_sc_u(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using up to `threads_num` threads.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_threads_sc_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_bs_threads_sc_u(hashes, conf.seed_size, core, threads_num, seed_chooser, conf.loading_factor_1000)
    }


    /// Constructs [`Partial`] from given key `hashes` and configuration, using a single thread.
    pub fn with_hashes_conf_sc<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> Self
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_sc(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using up to `threads_num` threads.
    pub fn with_hashes_conf_threads_sc<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> Self
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_bs_threads_sc(hashes, conf.seed_size, core, threads_num, seed_chooser, conf.loading_factor_1000)
    }


    /// Constructs [`Partial`] from given key `hashes` and configuration, using a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_sc_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_sc_u(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using the W=1 construction and a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_w1_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_w1_sc_u(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using the W=1 construction and up to `threads_num` threads.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_w1_threads_sc_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_w1_threads_sc_u(hashes, conf.seed_size, core, threads_num, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using the W=1 construction and a single thread.
    pub fn with_hashes_conf_w1_sc<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> Self
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_w1_sc(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using the W=1 construction and up to `threads_num` threads.
    pub fn with_hashes_conf_w1_threads_sc<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> Self
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_w1_threads_sc(hashes, conf.seed_size, core, threads_num, seed_chooser, conf.loading_factor_1000)
    }

    /// Constructs [`Partial`] from given key `hashes` and configuration, using the W=1 construction and a single thread.
    /// Returns the function and the number of keys (hashes) without assigned values.
    pub fn with_hashes_conf_w1_sc_u<CC, SC, S>(hashes: &mut [u64], conf: &Conf<SS, CC, S>, seed_chooser: SC) -> (Self, usize)
        where CC: CoreConf<Core = C>, SC: SeedChooserConf<Core = SCC>
    {
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        Self::with_hashes_bps_core_w1_sc_u(hashes, conf.seed_size, core, seed_chooser, conf.loading_factor_1000)
    }
}



impl<C: Core, SS: SeedSize, SCC: SeedChooserCore, S> Partial<C, SS, SCC, S> {
    /// Returns value assigned to the given key hash or `None`.
    #[inline(always)]
    pub fn get_for_hash(&self, key_hash: u64) -> Option<usize> {
        let seed = unsafe { self.seeds.seed_for(self.seed_size, key_hash) };
        (seed != 0).then(|| self.seed_chooser.f(key_hash, seed, &self.seeds.core))
    }

    /// Prefetches the cache line containing the seed that [`Partial::get_for_hash`] reads
    /// for the given `key_hash`.
    #[inline(always)]
    pub fn prefetch_for_hash(&self, key_hash: u64) {
        self.seeds.prefetch(self.seed_size, key_hash)
    }

    fn build_st<'k, BE, SC>(hashes: &'k mut [u64], seed_size: SS, core: C, hasher: S, seed_chooser: SC, bucket_evaluator: BE)
     -> (Self, BuildConf<'k, C, BE, SS, SC>)
        where BE: BucketEvaluator, C: Core, SC: SeedChooser<Core=SCC>
    {
        hashes.voracious_sort();
        let (seeds, build_conf) = build_st(hashes, core, seed_size, bucket_evaluator, seed_chooser.clone());
        (Self {
            seeds: SeedEx{ seeds, core },
            hasher,
            seed_chooser: seed_chooser.core(),
            seed_size
        }, build_conf)
    }

    fn build_mt<'k, BE, SC>(hashes: &'k mut [u64], seed_size: SS, core: C, threads_num: usize, hasher: S, seed_chooser: SC, bucket_evaluator: BE)
     -> (Self, BuildConf<'k, C, BE, SS, SC>)
        where BE: BucketEvaluator + Sync, SC: SeedChooser<Core=SCC>, BE::Value: Send, C: Core
    {
        if threads_num == 1 { return Self::build_st(hashes, seed_size, core, hasher, seed_chooser, bucket_evaluator); }
        hashes.voracious_mt_sort(threads_num);
        let (seeds, build_conf) = build_mt(hashes, core, seed_size, bucket_evaluator, seed_chooser.clone(), threads_num);
        (Self {
            seeds: SeedEx{ seeds, core },
            hasher,
            seed_chooser: seed_chooser.core(),
            seed_size,
        }, build_conf)
    }

    fn build_w1_st<'k, SC>(hashes: &'k mut [u64], seed_size: SS, core: C, hasher: S, seed_chooser: SC)
     -> (Self, W1BuildConf<'k, C, SS, SC>)
        where SC: SeedChooserW1<Core=SCC>
    {
        hashes.voracious_sort();
        let (seeds, build_conf) = build_w1_st(hashes, core, seed_size, seed_chooser.clone());
        (Self {
            seeds: SeedEx{ seeds, core },
            hasher,
            seed_chooser: seed_chooser.core(),
            seed_size
        }, build_conf)
    }

    fn build_w1_mt<'k, SC>(hashes: &'k mut [u64], seed_size: SS, core: C, threads_num: usize, hasher: S, seed_chooser: SC)
     -> (Self, W1BuildConf<'k, C, SS, SC>)
        where SC: SeedChooserW1<Core=SCC>
    {
        if threads_num == 1 { return Self::build_w1_st(hashes, seed_size, core, hasher, seed_chooser); }
        hashes.voracious_mt_sort(threads_num);
        let (seeds, build_conf) = build_w1_mt(hashes, core, seed_size, seed_chooser.clone(), threads_num);
        (Self {
            seeds: SeedEx{ seeds, core },
            hasher,
            seed_chooser: seed_chooser.core(),
            seed_size,
        }, build_conf)
    }
}

impl<C: Core, SS: SeedSize, SCC: SeedChooserCore, S> Partial<C, SS, SCC, S> {
    /// Returns output range of minimal (perfect or k-perfect) function for given number of keys,
    /// i.e. 1 + maximum value that minimal function can return.
    #[inline(always)] pub fn minimal_output_range(&self, num_of_keys: u32) -> usize {
        self.seed_chooser.minimal_output_range(num_of_keys as usize)
    }

    /// Returns output range of `self`, i.e. 1 + maximum value that `self` can return.
    pub fn output_range(&self) -> usize {
        self.seeds.core.output_range(self.seed_chooser, self.seed_size.into())
    }
}

impl<C: Core, SS: SeedSize, SCC: SeedChooserCore, S: BuildHasher> Partial<C, SS, SCC, S> {
    /// Returns value assigned to the given `key` or `None`.
    /// 
    /// The returned value is in the range from `0` (inclusive) to the number of elements in the input key collection (exclusive).
    /// `key` must come from the input key collection given during construction.
    #[inline(always)]
    pub fn get<K>(&self, key: &K) -> Option<usize> where K: Hash + ?Sized {
        self.get_for_hash(self.hasher.hash_one(key))
    }

    /// Prefetches the cache line containing the seed that [`Partial::get`] reads for the given `key`.
    ///
    /// Intended for batching lookups: prefetch a batch of keys, then evaluate them with [`Partial::get`].
    #[inline(always)]
    pub fn prefetch<K>(&self, key: &K) where K: Hash + ?Sized {
        self.prefetch_for_hash(self.hasher.hash_one(key))
    }

    /// Returns [`Partial`] function and number of keys with unassigned values for given `keys`,
    /// using a single thread and given parameters.
    pub fn with_keys_conf_sc_u<K, CC, BE, SC>(keys: impl Iterator<Item = K>, conf: Conf<SS, CC, S>, seed_chooser: SC)
     -> (Self, usize)
        where K: Hash, CC: CoreConf<Core = C>, SC: SeedChooserConf<Core=SCC>
    {
        let mut hashes: Box<[_]> = keys.map(|k| conf.hasher.hash_one(k)).collect();
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        let (bucket_evaluator, seed_chooser) = seed_chooser.evaluators(conf.seed_size.into(), core.slice_len(), conf.loading_factor_1000);
        let (f, build_conf) = Self::build_st(&mut hashes, conf.seed_size, core, conf.hasher, seed_chooser, bucket_evaluator);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }

    /// Returns [`Partial`] function and number of keys with unassigned values for given `keys`,
    /// using the W=1 construction, a single thread and given parameters.
    pub fn with_keys_conf_w1_sc_u<K, CC, SC>(keys: impl Iterator<Item = K>, conf: Conf<SS, CC, S>, seed_chooser: SC)
     -> (Self, usize)
        where K: Hash, CC: CoreConf<Core = C>, SC: SeedChooserConf<Core=SCC>
    {
        let mut hashes: Box<[_]> = keys.map(|k| conf.hasher.hash_one(k)).collect();
        let core = seed_chooser.f_core_lf(hashes.len(), conf.loading_factor_1000, &conf.core_conf, conf.bits_per_seed());
        let seed_chooser = seed_chooser.seed_chooser_w1(conf.seed_size.into(), core.slice_len(), conf.loading_factor_1000);
        let (f, build_conf) = Self::build_w1_st(&mut hashes, conf.seed_size, core, conf.hasher, seed_chooser);
        let unassigned = build_conf.bumped_len(&f.seeds.seeds);
        (f, unassigned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phast::{ProdOfValues, SeedOnly, SeedOnlyK};
    use seedable_hash::BuildSeededHasher;
    use std::collections::HashSet;

    /// Verifies that `f` assigns distinct values from its output range to the keys
    /// with the given `hashes` and returns `None` for exactly `unassigned` of them.
    fn verify_partial_w1<C, SS, SCC>(f: &Partial<C, SS, SCC, ()>, hashes: &[u64], unassigned: usize)
        where C: Core, SS: SeedSize, SCC: SeedChooserCore
    {
        let mut used_values = HashSet::with_capacity(hashes.len());
        let mut unassigned_count = 0;
        for &hash in hashes {
            match f.get_for_hash(hash) {
                Some(value) => {
                    assert!(value < f.output_range());
                    assert!(used_values.insert(value), "value {value} assigned more than once");
                }
                None => unassigned_count += 1,
            }
        }
        assert_eq!(unassigned_count, unassigned);
    }

    #[test]
    fn w1_construction_single_thread() {
        let conf = Conf::generic8(400);
        let mut hashes: Box<[u64]> = (0..1000u64).map(|key| conf.hasher.hash_one(key, 0)).collect();
        let (f, unassigned) = Partial::with_hashes_conf_w1_sc_u(&mut hashes, &conf, SeedOnly(ProdOfValues));
        verify_partial_w1(&f, &hashes, unassigned);
    }

    #[test]
    fn w1_construction_multi_thread() {
        let conf = Conf::generic8(50);
        let mut hashes: Vec<u64> = (0..5000u64).map(|key| conf.hasher.hash_one(key, 0)).collect();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let (f, unassigned) = pool.install(||
            Partial::with_hashes_conf_w1_threads_sc_u(&mut hashes, &conf, 2, SeedOnly(ProdOfValues)));
        verify_partial_w1(&f, &hashes, unassigned);
    }

    /// Verifies the W=1 construction with a k-perfect chooser for `k=1`,
    /// which uses the dedicated W=1 seed chooser and seed evaluator of [`SeedOnlyK`].
    #[test]
    fn w1_construction_k1() {
        let conf = Conf::default_generic8_k(1);
        let mut hashes: Box<[u64]> = (0..1000u64).map(|key| conf.hasher.hash_one(key, 0)).collect();
        let (f, unassigned) = Partial::with_hashes_conf_w1_sc_u(&mut hashes, &conf, SeedOnlyK::new(1));
        verify_partial_w1(&f, &hashes, unassigned);
    }
}
