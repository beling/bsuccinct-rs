//! [`Function2`] – a variant of PHast whose last layer is built as regular PHast,
//! which makes it compatible with almost all seed choosers.

use std::{hash::Hash, io};

use crate::{phast::{Conf, CoreConf, ProdOfValues, RandomPlacement, SeedChooserCore, ShiftOnlyWrapped, ShiftWrappedCore, conf::Core, function::{Level, SeedEx, build_level_from_slice_mt, build_level_from_slice_st, build_level_mt, build_level_st}, seed_chooser::{SeedChooserBase, SeedChooserConf, SeedNoBumpCore, SeedOnlyNoBump}}, seeds::{Bits8, SeedSize}};
use super::{builder::build_last_level, conf::GenericCore, CompressedArray, DefaultCompressedArray};
use binout::{Serializer as _, VByte};
use bitm::BitAccess;
use dyn_size_of::GetSize;
use seedable_hash::{BuildDefaultSeededHasher, BuildSeededHasher};
use voracious_radix_sort::RadixSort;

/// PHast (Perfect Hashing made fast) - Minimal Perfect Hash Function
/// with very fast evaluation and size below 2 bits/key
/// developed by Piotr Beling and Peter Sanders.
/// 
/// The last layer (when the number of keys is small) is constructed using regular PHast.
/// This makes `Function2` compatible with almost all [`SeedChooserConf`]s (including non-wrapping `ShiftOnly`).
/// 
/// It can be used with the following [`SeedChooserConf`]s (which specify a particular PHast variant):
/// [`ShiftOnly`](crate::phast::ShiftOnly) (PHast+ without wrapping),
/// [`ShiftOnlyWrapped`](crate::phast::ShiftOnlyWrapped) (PHast+ with wrapping),
/// [`ShiftSeedWrapped`](crate::phast::ShiftSeedWrapped) (PHast/PHast+ hybrid),
/// [`SeedOnly`](crate::phast::SeedOnly) (regular PHast).
/// 
/// Note that some [`SeedChooserConf`]s can also be used with [`Function`](crate::phast::Function).
/// 
/// See:
/// Piotr Beling, Peter Sanders, *PHast - Perfect Hashing made fast*, 2025, <https://arxiv.org/abs/2504.17918>
pub struct Function2<C: Core, SS, SCC = ShiftWrappedCore, CA = DefaultCompressedArray, S = BuildDefaultSeededHasher>
    where SS: SeedSize
{
    /// Seeds and core of the first level.
    level0: SeedEx<SS::VecElement, C>,
    /// Values of keys bumped at the first level.
    bumped_index_to_value: CA,
    /// Levels used to map the keys bumped at the first level to indexes in `bumped_index_to_value`
    /// (built while there are more keys than `SCC::FUNCTION2_THRESHOLD`).
    bumped_to_index: Box<[Level<SS::VecElement, C>]>,
    /// Hasher used to hash keys.
    hasher: S,
    /// The (no-bumping) last level that maps the remaining bumped keys to free values.
    last_level: Level<<Bits8 as SeedSize>::VecElement, GenericCore<RandomPlacement>>,
    /// Seed used to hash keys for the `last_level`.
    last_level_seed: u64,
    /// Core of the seed chooser used at evaluation time.
    seed_chooser: SCC,
    /// Seed size (number of bits per seed).
    seed_size: SS,
}

impl<C: Core, SC, SS: SeedSize, CA, S> GetSize for Function2<C, SS, SC, CA, S> where CA: GetSize {
    fn size_bytes_dyn(&self) -> usize {
        self.level0.size_bytes_dyn() +
            self.bumped_index_to_value.size_bytes_dyn() +
            self.bumped_to_index.size_bytes_dyn() +
            self.last_level.size_bytes_dyn()
    }
    fn size_bytes_content_dyn(&self) -> usize {
        self.level0.size_bytes_content_dyn() +
            self.bumped_index_to_value.size_bytes_content_dyn() +
            self.bumped_to_index.size_bytes_content_dyn() +
            self.last_level.size_bytes_content_dyn()
    }
    const USES_DYN_MEM: bool = true;
}

impl<C: Core, SS: SeedSize, SC, CA, S> Function2<C, SS, SC, CA, S> {
    /// Returns the number of levels of `self` (including the first and the last ones).
    #[inline] pub fn levels(&self) -> usize { self.bumped_to_index.len()+1 }
}

impl<C: Core, SS: SeedSize, SCC: SeedChooserCore, CA: CompressedArray, S: BuildSeededHasher> Function2<C, SS, SCC, CA, S> {
    
    /// Returns value assigned to the given `key`.
    /// 
    /// The returned value is in the range from `0` (inclusive) to the number of elements in the input key `self.output_range()` (exclusive).
    /// `key` must come from the input key collection given during construction.
    #[inline(always)]   //inline(always) is important here
    pub fn get<K>(&self, key: &K) -> usize where K: Hash + ?Sized {
        /*let key_hash = self.hasher.hash_one(key, 0);
        let seed = unsafe { self.level0.seed_for(self.seed_size, key_hash) };
        if seed != 0 { return self.seed_chooser.f(key_hash, seed, &self.level0.conf); }*/
        if let Some(result) = self.seed_chooser.try_f(self.seed_size, &self.level0.seeds, self.hasher.hash_one(key, 0), &self.level0.core) {
            return result;
        }

        for level_nr in 0..self.bumped_to_index.len() {
            let l = &self.bumped_to_index[level_nr];
            /*let key_hash = self.hasher.hash_one(key, level_nr as u64 + 1);
            let seed = unsafe { l.seeds.seed_for(self.seed_size, key_hash) };
            if seed != 0 {
                return self.unassigned.get(self.seed_chooser.f(key_hash, seed, &l.seeds.conf) + l.shift)
            }*/
            if let Some(result) = self.seed_chooser.try_f(self.seed_size, &l.seeds.seeds, self.hasher.hash_one(key, level_nr as u64 + 1), &l.seeds.core) {
                return self.bumped_index_to_value.get(result + l.shift);
            }
        }

        let key_hash = self.hasher.hash_one(key, self.last_level_seed);
        let seed = unsafe { self.last_level.seeds.seed_for(Bits8, key_hash) };
        self.bumped_index_to_value.get(SeedOnlyNoBump(ProdOfValues).f(key_hash, seed, &self.last_level.seeds.core) + self.last_level.shift)
    }

    /// Prefetches the cache line containing the seed that [`Function2::get`] reads first
    /// for the given `key`, i.e. the seed of the key's bucket in the first level.
    ///
    /// Intended for batching lookups: prefetch a batch of keys, then evaluate them with [`Function2::get`].
    #[inline(always)]
    pub fn prefetch<K>(&self, key: &K) where K: Hash + ?Sized {
        self.level0.prefetch(self.seed_size, self.hasher.hash_one(key, 0))
    }

    /// Constructs [`Function2`] for given `keys`, using a single thread and given configuration.
    /// `keys` cannot contain duplicates.
    pub fn with_vec_conf_sc<K, CC, SC>(mut keys: Vec::<K>, conf: Conf<SS, CC, S>, seed_chooser: SC) -> Self
        where K: Hash, SC: SeedChooserConf<Core = SCC>, CC: CoreConf<Core = C> 
    {
        let number_of_keys = keys.len();
        Self::_new(|conf| {
            let (level0, unassigned_values) =
                build_level_st(&mut keys, seed_chooser.output_range(number_of_keys, conf.loading_factor_1000), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, &conf.hasher, seed_chooser.clone(), 0);
            (keys, level0, unassigned_values)
        }, |keys, level_nr, conf| {
            build_level_st(keys, seed_chooser.minimal_output_range(keys.len()), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, &conf.hasher, seed_chooser.clone(), level_nr)
        }, conf, seed_chooser.core(), number_of_keys)
    }

    /// Constructs [`Function2`] for given `keys`, using multiple (given number of) threads and given configuration.
    /// `keys` cannot contain duplicates.
    pub fn with_vec_conf_threads_sc<K, CC, SC>(mut keys: Vec::<K>, conf: Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> Self
        where K: Hash+Sync+Send, S: Sync, SC: SeedChooserConf<Core = SCC>, CC: CoreConf<Core = C>  {
        if threads_num == 1 { return Self::with_vec_conf_sc(keys, conf, seed_chooser); }
        let number_of_keys = keys.len();
        Self::_new(|conf| {
            let (level0, unassigned_values) =
                build_level_mt(&mut keys, seed_chooser.output_range(number_of_keys, conf.loading_factor_1000), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, threads_num, &conf.hasher, seed_chooser.clone(), 0);
            (keys, level0, unassigned_values)
        }, |keys, level_nr, conf| {
            build_level_mt(keys, seed_chooser.minimal_output_range(keys.len()), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, threads_num, &conf.hasher, seed_chooser.clone(), level_nr)
        }, conf, seed_chooser.core(), number_of_keys)
    }


    /// Constructs [`Function2`] for given `keys`, using a single thread and given configuration.
    /// `keys` cannot contain duplicates.
    pub fn with_slice_conf_sc<K, CC, SC>(keys: &[K], conf: Conf<SS, CC, S>, seed_chooser: SC) -> Self
    where K: Hash+Clone, SC: SeedChooserConf<Core = SCC>, CC: CoreConf<Core = C>  {
        Self::_new(|conf| {
            build_level_from_slice_st(keys, seed_chooser.output_range(keys.len(), conf.loading_factor_1000), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, &conf.hasher, seed_chooser.clone(), 0)
        }, |keys, level_nr, conf| {
            build_level_st(keys, seed_chooser.minimal_output_range(keys.len()), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, &conf.hasher, seed_chooser.clone(), level_nr)
        }, conf, seed_chooser.core(), keys.len())
    }


    /// Constructs [`Function2`] for given `keys`, using multiple (given number of) threads and given configuration.
    /// `keys` cannot contain duplicates.
    pub fn with_slice_conf_threads_sc<K, CC, SC>(keys: &[K], conf: Conf<SS, CC, S>, threads_num: usize, seed_chooser: SC) -> Self
        where K: Hash+Sync+Send+Clone, S: Sync, SC: SeedChooserConf<Core = SCC>, CC: CoreConf<Core = C>  {
        if threads_num == 1 { return Self::with_slice_conf_sc(keys, conf, seed_chooser); }
        Self::_new(|conf| {
            build_level_from_slice_mt(keys, seed_chooser.output_range(keys.len(), conf.loading_factor_1000), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, threads_num, &conf.hasher, seed_chooser.clone(), 0)
        }, |keys, level_nr, conf| {
            build_level_mt(keys, seed_chooser.minimal_output_range(keys.len()), &conf.core_conf, conf.loading_factor_1000, conf.seed_size, threads_num, &conf.hasher, seed_chooser.clone(), level_nr)
        }, conf, seed_chooser.core(), keys.len())
    }

    /// Common construction: builds the first level with `build_first`, then (while the number of keys
    /// is greater than `SCC::FUNCTION2_THRESHOLD`) builds the next levels with `build_level`,
    /// and finally builds the last (no-bumping) level with [`Self::build_last_level`],
    /// which makes the function compatible with almost all seed choosers.
    #[inline]
    fn _new<K, BF, BL, CC>(build_first: BF, build_level: BL, conf: Conf<SS, CC, S>, seed_chooser: SCC, number_of_keys: usize) -> Self
        where BF: FnOnce(&Conf<SS, CC, S>) -> (Vec::<K>, SeedEx<SS::VecElement, C>, Box<[u64]>),
            BL: Fn(&mut Vec::<K>, u64, &Conf<SS, CC, S>) -> (SeedEx<SS::VecElement, C>, Box<[u64]>),
            K: Hash, CC: CoreConf<Core = C> 
        {
        let (mut keys, level0, unassigned_values) = build_first(&conf);
        //dbg!(keys.len(), unassigned_len, unassigned_values.bit_ones().count());
        debug_assert_eq!(keys.len(), unassigned_values.bit_ones().count());
        //Self::finish_building(keys, bits_per_seed, bucket_size100, threads_num, hasher, level0, unassigned_values, unassigned_len)
        let mut level0_unassigned = unassigned_values.bit_ones();
        let mut bumped_index_to_value = Vec::with_capacity(keys.len() * 3 / 2);

        let mut levels = Vec::with_capacity(16);
        let mut last = 0;
        //let max_keys = 2048.max(SC::extra_shift(bits_p))
        while keys.len() > SCC::FUNCTION2_THRESHOLD /*2048*2*/ {
            let keys_len = keys.len();
            //println!("{keys_len} {:.2}% keys bumped, {} {}% in {} self-collided buckets",
            //    keys_len as f64 / 100000.0,
                //crate::phast::seed_chooser::SELF_COLLISION_KEYS.load(std::sync::atomic::Ordering::SeqCst),
                //crate::phast::seed_chooser::SELF_COLLISION_KEYS.load(std::sync::atomic::Ordering::SeqCst) * 100 / keys_len as u64,
                //crate::phast::seed_chooser::SELF_COLLISION_BUCKETS.load(std::sync::atomic::Ordering::SeqCst));
            let (seeds, unassigned_values) =
                build_level(&mut keys, levels.len() as u64+1, &conf);
            let shift = bumped_index_to_value.len();
            for i in 0..keys_len {
                if CA::MAX_FOR_UNUSED {
                    if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                        last = level0_unassigned.next().unwrap();
                        bumped_index_to_value.push(last);
                    } else {
                        bumped_index_to_value.push(usize::MAX);
                    }
                } else {
                    if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                        last = level0_unassigned.next().unwrap();
                    }
                    bumped_index_to_value.push(last);
                }
            }
            levels.push(Level { seeds, shift });
        }
        //dbg!(keys.len());   // TODO keys.len()==0
        let mut last_seed = levels.len() as u64+1;
        let last_shift;
        let last_seeds =
        if keys.is_empty() {
            last_shift = 0;
            SeedEx{ seeds: Box::default(), core: GenericCore::<RandomPlacement>::empty() }
        } else {
            let (last_seeds, unassigned_values, _unassigned_len) =
                Self::build_last_level(keys, &conf.hasher, &mut last_seed);
            last_shift = bumped_index_to_value.len();
            for i in 0..last_seeds.core.output_range(SeedNoBumpCore, Bits8.into()) {
                if CA::MAX_FOR_UNUSED {
                    if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                        last = level0_unassigned.next().unwrap();
                        bumped_index_to_value.push(last);
                    } else {
                        bumped_index_to_value.push(usize::MAX);
                    }
                } else {
                    if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                        last = level0_unassigned.next().unwrap();
                    }
                    bumped_index_to_value.push(last);
                }
            }
            //drop(unassigned_values);
            last_seeds
        };
        debug_assert!(level0_unassigned.next().is_none());  // TODO
        drop(level0_unassigned);
        Self {
            level0,
            bumped_index_to_value: CA::new(bumped_index_to_value, last, number_of_keys),
            bumped_to_index: levels.into_boxed_slice(),
            hasher: conf.hasher,
            seed_chooser,
            last_level: Level { seeds: last_seeds, shift: last_shift },
            last_level_seed: last_seed,
            seed_size: conf.seed_size,
        }
    }

    /// Builds the last (no-bumping) level for the given (still bumped) `keys`;
    /// the hash seed used for the level is chosen automatically (incremented on failures),
    /// starting from `seed`. Returns the level, the bitmap of values free in the level
    /// and the number of free values.
    fn build_last_level<K>(keys: Vec::<K>, hasher: &S, seed: &mut u64)
        -> (SeedEx<<Bits8 as SeedSize>::VecElement, GenericCore<RandomPlacement>>, Box<[u64]>, usize)
        where K: Hash
    {
        let bits_per_seed = Bits8;
        let len100 = (keys.len()+10)*120;
        let core = SeedOnlyNoBump(ProdOfValues).minimal_generic_f_core((len100+50)/100,
            bits_per_seed.into(), 400, 0);  // TODO use turbo variant here
        let evaluator = SeedOnlyNoBump(ProdOfValues).bucket_evaluator(bits_per_seed.into(), core.slice_len(), 1000);  // minimal level: loading factor 1
        loop {
            let mut hashes: Box<[_]> = keys.iter().map(|k| hasher.hash_one(k, *seed)).collect();
            hashes.voracious_sort();    // maybe standard sort here?
            if let Some((seeds, unassigned_values, unassigned_len)) =
                build_last_level(&hashes, core, bits_per_seed, evaluator.clone())
            {
                return (SeedEx{ seeds, core }, unassigned_values, unassigned_len);
            }
            *seed += 1;
            //dbg!(*seed);
        }
    }

    /// Returns output range of minimal (perfect or k-perfect) function for given number of keys,
    /// i.e. 1 + maximum value that minimal function can return.
    #[inline(always)] pub fn minimal_output_range(&self, num_of_keys: usize) -> usize { self.seed_chooser.minimal_output_range(num_of_keys) }

    /// Returns output range of `self`, i.e. 1 + maximum value that `self` can return.
    pub fn output_range(&self) -> usize {
        self.level0.core.output_range(self.seed_chooser, self.seed_size.into())
    }

    /*#[inline(always)]
    fn finish_building<K>(mut keys: Vec::<K>, bits_per_seed: SS, bucket_size100: u32, threads_num: usize, hasher: S, level0: SeedEx<SS>, unassigned_values: Box<[u64]>, unassigned_len: usize) -> Self where K: Hash+Sync+Send, S: Sync {
        let mut level0_unassigned = unassigned_values.bit_ones();
        let mut unassigned = Vec::with_capacity(unassigned_len * 3 / 2);

        let mut levels = Vec::with_capacity(16);
        let mut last = 0;
        while !keys.is_empty() {
            let keys_len = keys.len();
            let (seeds, unassigned_values, _unassigned_len) =
                Self::build_level(&mut keys, bits_per_seed, bucket_size100, threads_num, &hasher, levels.len() as u32+1);
            let shift = unassigned.len();
            for i in 0..keys_len {
                if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                    last = level0_unassigned.next().unwrap();                    
                }
                unassigned.push(last);
            }
            levels.push(Level { seeds, shift });
        }
        debug_assert!(level0_unassigned.next().is_none());
        drop(level0_unassigned);

        let mut builder = CA::Builder::new(unassigned.len(), last);
        builder.push_all(unassigned);

        Self {
            level0,
            unassigned: CA::finish(builder),
            levels: levels.into_boxed_slice(),
            hasher,
        }
    }*/

    /*pub fn new2<K>(mut keys: Vec::<K>, bits_per_seed: SS, bucket_size100: u32, threads_num: usize, hasher: S) -> Self where K: Hash+Sync+Send, S: Sync {
        let keys_len = keys.len();
        let (level0, unassigned_values, _unassigned_len) =
            Self::build_level(&mut keys, bits_per_seed, bucket_size100, threads_num, &hasher, 0);
        let largest_unassigned = bitmap_largest(&unassigned_values, keys_len);

        let mut levels_data = Vec::with_capacity(16);
        let mut total_len = 0;
        while !keys.is_empty() {
            let keys_len = keys.len();
            let (seeds, unassigned_values, _unassigned_len) =
                Self::build_level(&mut keys, bits_per_seed, bucket_size100, threads_num, &hasher, levels_data.len() as u32+1);
            levels_data.push((seeds, unassigned_values, keys_len, total_len));
            total_len += keys_len;
        }
        let mut levels = Vec::with_capacity(levels_data.len());
        let mut builder = CA::Builder::new(total_len, largest_unassigned);
        let mut level0_unassigned = unassigned_values.bit_ones();
        let mut last = 0;
        for (seeds, unassigned_values, keys_len, shift) in levels_data {
            for i in 0..keys_len {
                if !unsafe{unassigned_values.get_bit_unchecked(i)} {
                    last = level0_unassigned.next().unwrap();                    
                }
                builder.push(last);
            }
            levels.push(Level { seeds, shift });
        }
        debug_assert!(level0_unassigned.next().is_none());
        drop(level0_unassigned);

        Self {
            level0,
            unassigned: CA::finish(builder),
            levels: levels.into_boxed_slice(),
            hasher,
        }
    }*/

    /// Writes `self` to the `output`.
    pub fn write(&self, output: &mut dyn io::Write) -> io::Result<()>
    {
        self.seed_chooser.write(output)?;
        self.level0.write(output, self.seed_size)?;
        self.bumped_index_to_value.write(output)?;
        VByte::write(output, self.bumped_to_index.len())?;
        for level in &self.bumped_to_index {
            level.write(output, self.seed_size)?;
        }
        VByte::write(output, self.last_level_seed)?;
        self.last_level.write(output, Bits8)?;
        Ok(())
    }

    /// Returns number of bytes which `write` will write.
    pub fn write_bytes(&self) -> usize {
        self.seed_chooser.write_bytes() +
        self.level0.write_bytes() +
        self.bumped_index_to_value.write_bytes() +
        VByte::size(self.bumped_to_index.len()) +
        self.bumped_to_index.iter().map(|l| l.write_bytes()).sum::<usize>() +
        VByte::size(self.last_level_seed) +
        self.last_level.write_bytes()
    }

    /// Read `Self` from the `input`. `hasher` must be the same as used by the structure written.
    pub fn read_with_hasher(input: &mut dyn io::Read, hasher: S) -> io::Result<Self> {
        let seed_chooser = SCC::read(input)?;
        let (seed_size, level0) = SeedEx::read(input)?;
        let unassigned = CA::read(input)?;
        let levels_num: usize = VByte::read(input)?;
        let mut levels = Vec::with_capacity(levels_num);
        for _ in 0..levels_num {
            levels.push(Level::read::<SS>(input)?.1);
        }
        let last_level_seed = VByte::read(input)?;
        let last_level = Level::read::<Bits8>(input)?.1;
        Ok(Self { level0, bumped_index_to_value: unassigned, bumped_to_index: levels.into_boxed_slice(), hasher, seed_chooser, seed_size, last_level, last_level_seed })
    }
}

impl<C: Core, SS: SeedSize> Function2<C, SS, ShiftWrappedCore, DefaultCompressedArray, BuildDefaultSeededHasher> {

    /// Read `Self` from the `input`. Uses default hasher and seed chooser.
    pub fn read(input: &mut dyn io::Read) -> io::Result<Self> {
        Self::read_with_hasher(input, BuildDefaultSeededHasher::default())
    }
}

impl Function2<GenericCore, Bits8, ShiftWrappedCore, DefaultCompressedArray, BuildDefaultSeededHasher> {
    /// Constructs [`Function2`] for given `keys`, using a single thread.
    /// 
    /// `keys` cannot contain duplicates.
    pub fn from_vec_st<K>(keys: Vec::<K>) -> Self where K: Hash {
        Self::with_vec_conf_sc(keys, Conf::default_generic8(), ShiftOnlyWrapped)
    }

    /// Constructs [`Function2`] for given `keys`, using multiple threads.
    /// 
    /// `keys` cannot contain duplicates.
    pub fn from_vec_mt<K>(keys: Vec::<K>) -> Self where K: Hash+Send+Sync {
        Self::with_vec_conf_threads_sc(keys, Conf::default_generic8(),
        std::thread::available_parallelism().map_or(1, |v| v.into()), ShiftOnlyWrapped)
    }

    /// Constructs [`Function2`] for given `keys`, using a single thread.
    /// 
    /// `keys` cannot contain duplicates.
    pub fn from_slice_st<K>(keys: &[K]) -> Self where K: Hash+Clone {
        Self::with_slice_conf_sc(keys, Conf::default_generic8(), ShiftOnlyWrapped)
    }

    /// Constructs [`Function2`] for given `keys`, using multiple threads.
    /// 
    /// `keys` cannot contain duplicates.
    pub fn from_slice_mt<K>(keys: &[K]) -> Self where K: Hash+Clone+Send+Sync {
        Self::with_slice_conf_threads_sc(keys, Conf::default_generic8(),
        std::thread::available_parallelism().map_or(1, |v| v.into()), ShiftOnlyWrapped)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::utils::tests::test_mphf;

    fn test_read_write<C, SS>(h: &Function2::<C, SS>)
        where SS: SeedSize, SS::VecElement: std::fmt::Debug+PartialEq, C: Core + PartialEq + std::fmt::Debug,
    {
        let mut buff = Vec::new();
        h.write(&mut buff).unwrap();
        assert_eq!(buff.len(), h.write_bytes());
        let read = Function2::<C, SS>::read(&mut &buff[..]).unwrap();
        assert_eq!(h.level0.core, read.level0.core);
        assert_eq!(h.bumped_to_index.len(), read.bumped_to_index.len());
        for (hl, rl) in h.bumped_to_index.iter().zip(&read.bumped_to_index) {
            assert_eq!(hl.shift, rl.shift);
            assert_eq!(hl.seeds.core, rl.seeds.core);
            assert_eq!(hl.seeds.seeds, rl.seeds.seeds);
        }
    }

    #[test]
    fn test_small() {
        let input = [1, 2, 3, 4, 5];
        let f = Function2::from_slice_st(&input);
        test_mphf(&input, |key| Some(f.get(key)));
        test_read_write(&f);
    }

    #[test]
    fn test_small2() {
        let input = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21];
        let f = Function2::from_slice_st(&input);
        test_mphf(&input, |key| Some(f.get(key)));
        test_read_write(&f);
    }
}