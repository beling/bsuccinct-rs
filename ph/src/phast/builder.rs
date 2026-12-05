//! Building of the PHast function levels (bucket placement).

use std::{cmp::Reverse, collections::BinaryHeap, ops::Range};
use bitm::{BitAccess, BitVec};
use rayon::iter::{IntoParallelRefMutIterator, ParallelIterator};

use crate::{phast::{ProdOfValues, SeedChooserConf, conf::Core}, seeds::SeedSize};
use super::{cyclic::CyclicSet, evaluator::BucketEvaluator, seed_chooser::{SeedChooser, SeedChooserCore, SeedOnlyNoBump}, MAX_WINDOW_SIZE, WINDOW_SIZE};
use rayon::prelude::*;

/// Counts the number of keys in each bucket, using a single thread.
#[inline]
fn bucket_sizes_st<C: Core>(keys: &[u64], core: &C) -> Box<[usize]> {
    let mut buckets = vec![0; core.buckets_num() + 1].into_boxed_slice();
    for key in keys.iter() { unsafe{ *buckets.get_unchecked_mut(core.bucket_for(*key)) += 1 } }
    buckets
}

/// Counts the number of keys in each bucket, using up to `threads_num` threads.
/// `keys` must be sorted (they are partitioned between the threads without reordering).
fn bucket_sizes_mt<C: Core>(keys: &[u64], conf: &C, mut threads_num: usize) -> Box<[usize]> { // TODO pass conf values to make fn non-generic
    //let mut threads_num = rayon::current_num_threads().min(keys.len() / (8*4096));
    threads_num = threads_num.min(keys.len() / (8*4096));
    if threads_num <= 1 { return bucket_sizes_st(keys, conf); }
    let mut buckets = vec![0; conf.buckets_num() + 1].into_boxed_slice();
    let mut threads = Vec::with_capacity(threads_num);
    let mut remaining_buckets = &mut buckets[..];
    let mut remaining_first = 0;
    let mut key_idx = 0;
    while key_idx < keys.len() {
        let mut new_key_idx = key_idx + (keys.len() - key_idx) / threads_num;
        if let Some(mut last_bucket_for_thread) = keys.get(new_key_idx).map(|key| conf.bucket_for(*key)) {
            let keys_for_thread = &keys[key_idx..new_key_idx];
            unsafe{ *remaining_buckets.get_unchecked_mut(last_bucket_for_thread-remaining_first) += 1 };
            new_key_idx += 1;
            while new_key_idx < keys.len() {
                let b = conf.bucket_for(keys[new_key_idx]);
                unsafe{ *remaining_buckets.get_unchecked_mut(b-remaining_first) += 1 };
                new_key_idx += 1;
                if b != last_bucket_for_thread { break; }
            }
            last_bucket_for_thread += 1;
            let thread_buckets;
            (thread_buckets, remaining_buckets) = remaining_buckets.split_at_mut(last_bucket_for_thread-remaining_first);
            threads.push((keys_for_thread, thread_buckets, remaining_first));
            remaining_first = last_bucket_for_thread;
        } else {
            break;
        }
        key_idx = new_key_idx;
        threads_num -= 1;
    }
    threads.push((&keys[key_idx..], remaining_buckets, remaining_first));
    threads.into_par_iter().for_each(|(keys, buckets, first)| {
        for key in keys.iter() {
            unsafe{ *buckets.get_unchecked_mut(conf.bucket_for(*key)-first) += 1 };
        }
    });
    buckets
}

/// Returns the value of `buckets[i]` accumulated with the preceding elements
/// and changes `buckets[i]` to the accumulated value (i.e. converts bucket sizes
/// into bucket begin indexes). Returns the sum of all original values.
#[inline(always)]
fn accumulative_sum(buckets: std::slice::IterMut<'_, usize>) -> usize {
    let mut sum = 0;
    for b in buckets { 
        let inc = *b; *b = sum; sum += inc;
        //let old_sum = sum; sum += *b; *b = old_sum;
    }
    sum
}

/// Calculate bucket_begin array using a single thread. `keys` must be sorted.
pub fn bucket_begin_st<C: Core>(keys: &[u64], conf: &C) -> Box<[usize]> {
    let mut buckets = bucket_sizes_st(keys, conf);
    let sum = accumulative_sum(buckets.iter_mut()); //bucket_lens
    debug_assert_eq!(sum, keys.len());
    buckets
}

/// Calculate bucket_begin array using up to `threads_num` threads. `keys` must be sorted.
pub fn bucket_begin_mt<C: Core>(keys: &[u64], conf: &C, threads_num: usize) -> Box<[usize]> {
    let mut buckets = bucket_sizes_mt(keys, conf, threads_num);
    let sum = accumulative_sum(buckets.iter_mut()); //bucket_lens
    debug_assert_eq!(sum, keys.len());
    buckets
}

/// Read-only data shared by all threads during the construction.
pub(crate) struct BuildConf<'k, C: Core, BE: BucketEvaluator, SS: SeedSize, SC: SeedChooserConf> {
    /// Core used to map key hashes to buckets, slices and values.
    core: C,
    /// Maximum number of buckets in the window (span).
    span_limit: u16,
    /// Evaluator deciding which bucket to activate next.
    evaluator: BE,
    /// Sorted array of key hashes.
    keys: &'k [u64],
    /// `bucket_begin[i]` is the index of the first key of bucket `i` in `keys`.
    bucket_begin: Box<[usize]>,
    /// Seed chooser used to choose seeds for buckets.
    pub(crate) seed_chooser: SC,
    /// Seed size.
    seed_size: SS
}

/// Creates a bit vector (of length `output_range`) with all bits set to 1,
/// except for bits at positions `output_range..` (if any) which are set to 0.
fn construct_unassigned(output_range: usize) -> Box<[u64]> {
    let mut unassigned_values = Box::with_filled_bits(output_range);
    if output_range % 64 != 0 {
        *unassigned_values.last_mut().unwrap() >>= 64 - output_range % 64;
    }
    unassigned_values
}

impl<'k, C: Core, BE: BucketEvaluator, SS: SeedSize, SC: SeedChooserConf> BuildConf<'k, C, BE, SS, SC> {
    /// Constructs `BuildConf` and a zeroed vector of seeds; `span_limit` is the window size
    /// (the maximum number of buckets in the priority queue),
    /// `bucket_begin` contains the begin indexes of the buckets in `keys`.
    #[inline]
    pub fn new(keys: &'k [u64], core: C, seed_size: SS, span_limit: u16, evaluator: BE, bucket_begin: Box<[usize]>, seed_chooser: SC) -> (Self, Box<[SS::VecElement]>) {
        //let seeds = Box::with_zeroed_bits(conf.buckets_num * conf.bits_per_seed() as usize);
        let seeds = core.new_seeds_vec(seed_size);
        (Self {
            core,
            span_limit,
            keys,
            bucket_begin,
            evaluator,
            seed_chooser,
            seed_size
        }, seeds)
    }

    /// Clears bits of `unassigned_values` occupied by the keys in given `bucket`.
    /// If the bucket is bumped, increases `unassigned_len` by the number of keys in the bucket.
    #[inline]
    pub fn clear_assigned_from_bucket(&self, bucket: usize, seeds: &[SS::VecElement], unassigned_values: &mut [u64], bumped_len: &mut usize) {
        let keys = &self.keys[self.bucket_begin[bucket]..self.bucket_begin[bucket+1]];
        let seed = unsafe{ self.seed_size.get_seed(seeds, bucket) };
        if SC::Core::BUMPING && seed == 0 { 
            *bumped_len += keys.len();
            return;
        }
        for key_hash in keys {
            //debug_assert!(unassigned_values.get_bit(self.seed_chooser.f(*key_hash, seed, &self.conf)));
            unassigned_values.clear_bit(self.seed_chooser.f(*key_hash, seed, &self.core));
        }
    }

    /// Calculates bitmap (with length = output range) of free values of 1-perfect function and the number of bumped keys.
    pub fn unassigned_values(&self, seeds: &[SS::VecElement]) -> (Box<[u64]>, usize) {
        let mut unassigned_values = construct_unassigned(self.core.output_range(self.seed_chooser.core(), self.seed_size.into()));
        let mut bumped_len = 0;
        for bucket in 0..self.bucket_begin.len()-1 {
            self.clear_assigned_from_bucket(bucket, seeds, &mut unassigned_values, &mut bumped_len);
        }
        (unassigned_values, bumped_len)
    }

    /// Calculates number of unassigned keys.
    pub fn bumped_len(&self, seeds: &[SS::VecElement]) -> usize {
        if !SC::Core::BUMPING { return 0; }
        (0..self.bucket_begin.len()-1)
            .filter(|bucket| unsafe{ self.seed_size.get_seed(seeds, *bucket) } == 0)
            .map(|bucket| self.bucket_begin[bucket+1] - self.bucket_begin[bucket])
            .sum()
    }

    /// Decreases `free_count`s occupied by the keys in given `bucket`. Increases `bumped_keys` if the `bucket` is bumped.
    #[inline]
    pub fn subtract_assigned_from_bucket(&self, bucket: usize, seeds: &[SS::VecElement], free_count: &mut [u16], bumped_keys: &mut usize) {
        let keys = &self.keys[self.bucket_begin[bucket]..self.bucket_begin[bucket+1]];
        let seed = unsafe{ self.seed_size.get_seed(seeds, bucket) };
        if SC::Core::BUMPING && seed == 0 {
            *bumped_keys += keys.len();
            return;
        }
        for key_hash in keys {
            //debug_assert!(free_count[self.seed_chooser.f(*key_hash, seed, &self.conf)] > 0);
            free_count[self.seed_chooser.f(*key_hash, seed, &self.core)] -= 1;
        }
    }

    /// Returns number of free values of k-perfect function as an array indexed by values and the total number of free values
    /// and the number of bumped keys.
    pub fn unassigned_values_k(&self, seeds: &[SS::VecElement]) -> (Box<[u16]>, usize) {
        let output_range = self.core.output_range(self.seed_chooser.core(), self.seed_size.into());
        let mut free_count = vec![self.seed_chooser.k(); output_range].into_boxed_slice();
        let mut bumped_len = 0;
        for bucket in 0..self.bucket_begin.len()-1 {
            self.subtract_assigned_from_bucket(bucket, seeds, &mut free_count, &mut bumped_len);
        }
        (free_count, bumped_len)
    }
}

/// Returns the gap size, i.e. number of buckets that separates regions
/// filled by the concurrent threads during the multi-threaded construction.
#[inline] fn gap_for(effective_slice_len: u16, bucket_num: usize, output_range: usize) -> usize {
    let effective_slice_len = effective_slice_len as usize;
    effective_slice_len * bucket_num / (output_range + 1 - effective_slice_len) + 1
}

/// Builds buckets without bumping; returns `None` if the building fails (no feasible seed
/// was found for some bucket, so the construction should be retried with another hash seed).
#[inline(always)]
pub(crate) fn try_nobump_build_st<'k, SC, BE, C, SS>(keys: &'k [u64], core: C, seed_size: SS, evaluator: BE, seed_chooser: SC, bucket_begin: Box<[usize]>)
-> Option<(Box<[SS::VecElement]>, BuildConf<'k, C, BE, SS, SC>)>
where C: Core, SC: SeedChooser, BE: BucketEvaluator, SS: SeedSize
{
    let (builder, mut seeds) = BuildConf::new(keys, core, seed_size, WINDOW_SIZE, evaluator, bucket_begin, seed_chooser);
    let mut tb = ThreadBuilder::<C, SC, _, _>::new(&builder, 0..core.buckets_num(), 0, &mut seeds);
    tb.build();
    if !tb.finished() { return None; }
    Some((seeds, builder))
}

/// Builds the last (no-bumping) level of [`Function2`](crate::phast::Function2),
/// i.e. a no-bumping PHast structure over `keys`; returns its seeds,
/// the bitmap of values free in the last level and the number of free values.
#[inline(always)]
pub(crate) fn build_last_level<C, BE, SS>(keys: &[u64], core: C, seed_size: SS, evaluator: BE)
-> Option<(Box<[SS::VecElement]>, Box<[u64]>, usize)>
where C: Core, BE: BucketEvaluator + Send + Sync, BE::Value: Send, SS: SeedSize
{
    let (seeds, builder) = try_nobump_build_st(keys, core, seed_size, evaluator, SeedOnlyNoBump(ProdOfValues), bucket_begin_st(keys, &core))?;
    let (unassigned_values, unassigned_len) = builder.unassigned_values(&seeds);
    Some((seeds, unassigned_values, unassigned_len))
}

/// Assign seeds to all non-empty buckets using a single thread and returns the seeds and the build configuration.
#[inline(always)]
pub(crate) fn build_st<'k, SC, BE, C, SS>(keys: &'k [u64], conf: C, seed_size: SS, evaluator: BE, seed_chooser: SC)
-> (Box<[SS::VecElement]>, BuildConf<'k, C, BE, SS, SC>)
where C: Core, SC: SeedChooser, BE: BucketEvaluator, SS: SeedSize
{
    let (builder, mut seeds) = BuildConf::new(keys, conf, seed_size, WINDOW_SIZE, evaluator, bucket_begin_st(keys, &conf), seed_chooser);
    ThreadBuilder::<C, SC, _, _>::new(&builder, 0..conf.buckets_num(), 0, &mut seeds).build();
    (seeds, builder)
}

/// Assign seeds to all non-empty buckets using up to `threads_num` threads and returns the seeds and the build configuration.
pub(crate) fn build_mt<'k, C, SC, BE, SS>(keys: &'k [u64], conf: C, seed_size: SS, evaluator: BE, seed_chooser: SC, threads_num: usize)
 -> (Box<[SS::VecElement]>, BuildConf<'k, C, BE, SS, SC>)
where C: Core + Sync, SC: SeedChooser, BE: BucketEvaluator + Sync, BE::Value: Send, SS: SeedSize
{
    //let threads_num = rayon::current_num_threads();
    let threads_num = threads_num.min(rayon::current_num_threads()).min(conf.buckets_num() / 4096).max(1);
    if threads_num == 1 {
        let (builder, mut seeds) = BuildConf::new(keys, conf, seed_size, WINDOW_SIZE, evaluator, bucket_begin_st(keys, &conf), seed_chooser);
        ThreadBuilder::<C, SC, _, _>::new(&builder, 0..conf.buckets_num(), 0, &mut seeds).build();
        return (seeds, builder);
    }
    let bucket_begin = bucket_begin_mt(keys, &conf, threads_num);   // moving down makes program slower
    let chunk_size = SS::VEC_ELEMENT_BIT_SIZE >> seed_size.into().trailing_zeros();
    // keys_per_thread = buckets number / max_threads rounded to multiple of chunk_size
    let buckets_per_thread = ((conf.buckets_num() + (threads_num*chunk_size)/2) / (threads_num*chunk_size)) * chunk_size;
    let seed_words_per_thread = buckets_per_thread * seed_size.into() as usize / SS::VEC_ELEMENT_BIT_SIZE;
    let (builder, mut seeds) = BuildConf::new(keys, conf, seed_size, WINDOW_SIZE, evaluator, bucket_begin, seed_chooser);
    let mut thread_builders = Vec::with_capacity(threads_num);
    let mut bucket_begin = 0;
    let mut remaining_seeds = &mut seeds[..];
    let gap = gap_for(conf.slice_len() + builder.seed_chooser.extra_shift(seed_size.into()),
        conf.buckets_num(), conf.output_range(builder.seed_chooser.core(), seed_size.into()));
    //dbg!(conf.slice_len(), bucket_size100, gap);
    for _ in 0..threads_num-1 {
        let seeds;
        (seeds, remaining_seeds) = remaining_seeds.split_at_mut(seed_words_per_thread);
        thread_builders.push(ThreadBuilder::new(&builder, bucket_begin..bucket_begin+buckets_per_thread, gap, seeds));
        bucket_begin += buckets_per_thread;
    }
    thread_builders.push(ThreadBuilder::<C, SC, _, _>::new(&builder, bucket_begin..conf.buckets_num(), 0, remaining_seeds));
    /*thread::scope(|s| {
        for thread in &mut thread_builders {
            s.spawn(|| thread.build());
        }
    });*/
    thread_builders.par_iter_mut().for_each(ThreadBuilder::<C, SC, _, _>::build);  // marginally faster than std
    for next in 1..thread_builders.len() {
        let prev = next-1;
        for bucket in 0..gap {
            let seed = unsafe{ seed_size.get_seed(thread_builders[next].seeds, bucket) } as u16;
            if SC::Core::BUMPING && seed == 0 { continue; }
            for key in &builder.keys[thread_builders[next].bucket_begin[bucket]..thread_builders[next].bucket_begin[bucket+1]] {
                builder.seed_chooser.add_used(&mut thread_builders[prev].used_values, builder.seed_chooser.f(*key, seed, &builder.core));
            }
        }
        thread_builders[prev].buckets_num += gap;
        thread_builders[prev].build();
    }
    drop(thread_builders);
    (seeds, builder)
}

/// The state of a builder that a seed chooser uses during construction.
///
/// It lets [`SeedChooser::best_seed`] obtain the parameters of the construction
/// from the builder instead of taking them as separate arguments.
pub trait BuildingState {
    /// Core used to map key hashes to buckets, slices and values.
    type Core: Core;

    /// Seed chooser used by the builder.
    type SeedChooser: SeedChooserConf;

    /// Returns the core used to map key hashes to buckets, slices and values.
    fn core(&self) -> Self::Core;

    /// Returns the number of bits per seed.
    fn bits_per_seed(&self) -> u8;

    /// Returns the number of the first bucket in the currently processed window.
    fn first_bucket_in_window(&self) -> usize;

    /// Returns the values used by the keys whose buckets have already been processed.
    fn used_values(&mut self) -> &mut <Self::SeedChooser as SeedChooserConf>::UsedValues;

    /// Returns the seed chooser used by the builder.
    fn seed_chooser(&self) -> &Self::SeedChooser;

    /// Returns the number of seeds, i.e. `2^`[`Self::bits_per_seed`].
    #[inline(always)] fn seeds_num(&self) -> u16 { 1 << self.bits_per_seed() }
}

/// Data stored by each thread.
// Align, to prevent false sharing, copied from crossbean library:
// Starting from Intel's Sandy Bridge, spatial prefetcher is now pulling pairs of 64-byte cache
// lines at a time, so we have to align to 128 bytes rather than 64.
//
// Sources:
// - https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-optimization-manual.pdf
// - https://github.com/facebook/folly/blob/1b5288e6eea6df074758f877c849b6e73bbb9fbb/folly/lang/Align.h#L107
//
// ARM's big.LITTLE architecture has asymmetric cores and "big" cores have 128-byte cache line size.
//
// Sources:
// - https://www.mono-project.com/news/2016/09/12/arm64-icache/
//
// powerpc64 has 128-byte cache line size.
//
// Sources:
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_ppc64x.go#L9
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/powerpc/include/asm/cache.h#L26
#[cfg_attr(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64",
    ),
    repr(align(128))
)]
// arm, mips, mips64, sparc, and hexagon have 32-byte cache line size.
//
// Sources:
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_arm.go#L7
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_mips.go#L7
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_mipsle.go#L7
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_mips64x.go#L9
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/sparc/include/asm/cache.h#L17
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/hexagon/include/asm/cache.h#L12
#[cfg_attr(
    any(
        target_arch = "arm",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "hexagon",
    ),
    repr(align(32))
)]
// m68k has 16-byte cache line size.
//
// Sources:
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/m68k/include/asm/cache.h#L9
#[cfg_attr(target_arch = "m68k", repr(align(16)))]
// s390x has 256-byte cache line size.
//
// Sources:
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_s390x.go#L7
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/s390/include/asm/cache.h#L13
#[cfg_attr(target_arch = "s390x", repr(align(256)))]
// x86, wasm, riscv, and sparc64 have 64-byte cache line size.
//
// Sources:
// - https://github.com/golang/go/blob/dda2991c2ea0c5914714469c4defc2562a907230/src/internal/cpu/cpu_x86.go#L9
// - https://github.com/golang/go/blob/3dd58676054223962cd915bb0934d1f9f489d4d2/src/internal/cpu/cpu_wasm.go#L7
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/riscv/include/asm/cache.h#L10
// - https://github.com/torvalds/linux/blob/3516bd729358a2a9b090c1905bd2a3fa926e24c6/arch/sparc/include/asm/cache.h#L19
//
// All others are assumed to have 64-byte cache line size.
#[cfg_attr(
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64",
        target_arch = "arm",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "hexagon",
        target_arch = "m68k",
        target_arch = "s390x",
    )),
    repr(align(64))
)]
struct ThreadBuilder<'k, C: Core, SC: SeedChooserConf, BE: BucketEvaluator, SS: SeedSize> {
    /// Read-only data shared with the other threads.
    conf: &'k BuildConf<'k, C, BE, SS, SC>,

    /// Buckets to process by the thread.
    bucket_begin: &'k [usize],

    /// Index of the first bucket of the thread (bucket indices of the thread
    /// are local; seed evaluators need global ones).
    first_bucket: usize,

    /// First bucket in the span.
    span_begin: usize,

    /// Number of buckets to process by the thread.
    buckets_num: usize,

    /// Values used by committed choices.
    used_values: SC::UsedValues,

    /// Next value to remove from `used_values`.
    value_to_clear: usize,

    /// Priority queue of the buckets in the window.
    candidates_to_active: BinaryHeap<(BE::Value, Reverse<usize>)>,    // (value, bucket)

    /// Buckets present in `candidates_to_active` (to allow fast membership tests).
    in_candidates_to_active: CyclicSet<{MAX_WINDOW_SIZE/64}>,

    /// Part of the seeds array filled by this thread.
    seeds: &'k mut [SS::VecElement],
}

impl<'k, C: Core, SC: SeedChooser, BE: BucketEvaluator, SS: SeedSize> ThreadBuilder<'k, C, SC, BE, SS> {
    /// Constructs the thread with a slice of buckets to process (`buckets`),
    /// the `gap` (number of last buckets not to fill in parallel)
    /// and the slice of `seeds` to fill by this thread.
    pub(crate) fn new(conf: &'k BuildConf<'k, C, BE, SS, SC>, buckets: Range<usize>, gap: usize, seeds: &'k mut [SS::VecElement]) -> Self {
        Self {
            used_values: conf.seed_chooser.empty_used_values(),
            conf,
            first_bucket: buckets.start,
            span_begin: 0,
            buckets_num: buckets.len()-gap,
            value_to_clear: 0,
            candidates_to_active: BinaryHeap::with_capacity(conf.span_limit as usize),
            in_candidates_to_active: CyclicSet::default(),
            bucket_begin: &conf.bucket_begin[buckets.start..buckets.end+1],
            seeds,
        }
    }

    /// Assigns seeds to all non-empty buckets assigned to this thread
    /// (processes the buckets in the order determined by the priority queue).
    pub(crate) fn build(&mut self) {
        //let mut seeds = vec![0; self.conf.buckets_num].into_boxed_slice();
        if !self.find_nonempty() { return; }
        self.value_to_clear = self.slice_begin(self.span_begin); // / 64;
        self.add_candidates_from(self.span_begin);
        while let Some((_, Reverse(best_bucket))) = self.candidates_to_active.pop() {
        //while let Some(best_bucket) = self.extract_best_bucket() {
            self.in_candidates_to_active.remove(best_bucket);
            let best_seed = self.best_seed(best_bucket);
            if !SC::Core::BUMPING && best_seed == u16::MAX { return; }
            //self.seeds.set_fragment(best_bucket, best_seed as u64, self.conf.conf.bits_per_seed());
            unsafe{ self.conf.seed_size.set_seed(self.seeds, best_bucket, best_seed) };
            if best_bucket == self.span_begin {
                let old_span_end = self.span_end();
                self.span_begin += 1;
                while self.span_begin < old_span_end && !self.in_candidates_to_active.contain(self.span_begin) {
                    self.span_begin += 1;
                }
                if self.span_begin == old_span_end && !self.find_nonempty() { return; }
                self.clear_used();
                self.add_candidates_from(old_span_end);
            }
        }
    }

    /// Move `span_begin` forward to the first non-empty bucket (and returns `true`)
    /// or to the end (and returns `false`).
    #[inline]
    fn find_nonempty(&mut self) -> bool {
        loop {
            if self.span_begin == self.buckets_num { return false; }
            if !self.bucket_is_empty(self.span_begin) { return true; }
            self.span_begin += 1;
        }
    }

    /// Returns whether the construction was successfully completed.
    #[inline]
    fn finished(&self) -> bool {
        self.span_begin == self.buckets_num
    }

    /// Adds buckets `[first_to_add, span_end())` to candidates queue.
    #[inline]
    fn add_candidates_from(&mut self, first_to_add: usize) {
        for bucket in first_to_add..self.span_end() {
            let bucket_size = self.bucket_size(bucket);
            if bucket_size != 0 {
                self.candidates_to_active.push((self.conf.evaluator.eval(bucket, bucket_size), Reverse(bucket)));
                self.in_candidates_to_active.add(bucket);
            }
        }
    }

    /// Clear used before span_begin.
    #[inline]
    pub fn clear_used(&mut self) {
        let end = self.slice_begin(self.span_begin); // / 64;
        while self.value_to_clear != end {  // TODO clear in 64-bit steps
            //self.used_values.remove(self.value_to_clear);
            self.conf.seed_chooser.clear_used(&mut self.used_values, self.value_to_clear);
            //self.used_values.remove_fragment_64(self.value_to_clear);
            self.value_to_clear += 1;
        }
    }

    /// Returns the minimal possible value of the first key in the given non-empty bucket.
    #[inline]
    fn slice_begin(&self, non_empty_bucket: usize) -> usize {
        self.conf.core.slice_begin(self.conf.keys[self.bucket_begin[non_empty_bucket]])
    }

    /// Returns the best seed for the given bucket (`0` means that the bucket is bumped).
    #[inline(always)]
    fn best_seed(&mut self, bucket_nr: usize) -> u16 {
        let keys = &self.conf.keys[self.bucket_begin[bucket_nr]..self.bucket_begin[bucket_nr+1]];
        SC::best_seed(self, keys, self.first_bucket + bucket_nr)
    }

    /// Number of the last bucket included in the span limit + 1.
    #[inline]
    pub(crate) fn span_end(&self) -> usize {
        (self.span_begin + self.conf.span_limit as usize).min(self.buckets_num)
    }

    /// Returns the number of keys in the given `bucket_nr`.
    #[inline]
    pub(crate) fn bucket_size(&self, bucket_nr: usize) -> usize {
        self.bucket_begin[bucket_nr+1] - self.bucket_begin[bucket_nr]
    }

    /// Returns `true` if the given `bucket_nr` is empty (contains no keys).
    #[inline]
    pub(crate) fn bucket_is_empty(&self, bucket_nr: usize) -> bool {
        self.bucket_begin[bucket_nr+1] == self.bucket_begin[bucket_nr]
    }
}

/// [`BuildingState`] implementation for [`ThreadBuilder`],
/// which processes the buckets in the order determined by the priority queue.
impl<'k, C: Core, SC: SeedChooser, BE: BucketEvaluator, SS: SeedSize> BuildingState for ThreadBuilder<'k, C, SC, BE, SS> {
    type Core = C;

    type SeedChooser = SC;

    #[inline(always)]
    fn core(&self) -> Self::Core {
        self.conf.core
    }

    #[inline(always)]
    fn bits_per_seed(&self) -> u8 {
        self.conf.seed_size.into()
    }

    #[inline(always)]
    fn first_bucket_in_window(&self) -> usize {
        self.first_bucket + self.span_begin
    }

    #[inline(always)]
    fn used_values(&mut self) -> &mut <Self::SeedChooser as SeedChooserConf>::UsedValues {
        &mut self.used_values
    }

    #[inline(always)]
    fn seed_chooser(&self) -> &Self::SeedChooser {
        &self.conf.seed_chooser
    }
}




/// Read-only configuration of the W=1 construction, which processes the buckets
/// in the order of increasing indexes (the window contains only one bucket).
///
/// It is a simplified version of [`BuildConf`], without the window size (`span_limit`)
/// and the bucket evaluator, which are not needed when the window has a fixed size of one.
pub(crate) struct W1BuildConf<'k, C: Core, SS: SeedSize, SC: SeedChooserConf> {
    /// Core used to map key hashes to buckets, slices and values.
    core: C,
    /// Sorted array of key hashes.
    keys: &'k [u64],
    /// `bucket_begin[i]` is the index of the first key of bucket `i` in `keys`.
    bucket_begin: Box<[usize]>,
    /// Seed chooser used to choose seeds for buckets.
    pub(crate) seed_chooser: SC,
    /// Seed size.
    seed_size: SS
}

impl<'k, C: Core, SS: SeedSize, SC: SeedChooser> W1BuildConf<'k, C, SS, SC> {
    /// Constructs `W1BuildConf` and a zeroed vector of seeds;
    /// `bucket_begin` contains the begin indexes of the buckets in `keys`.
    #[inline]
    pub fn new(keys: &'k [u64], core: C, seed_size: SS, bucket_begin: Box<[usize]>, seed_chooser: SC) -> (Self, Box<[SS::VecElement]>) {
        let seeds = core.new_seeds_vec(seed_size);
        (Self {
            core,
            keys,
            bucket_begin,
            seed_chooser,
            seed_size
        }, seeds)
    }

    /// Calculates number of unassigned keys.
    pub fn bumped_len(&self, seeds: &[SS::VecElement]) -> usize {
        if !SC::Core::BUMPING { return 0; }
        (0..self.bucket_begin.len()-1)
            .filter(|bucket| unsafe{ self.seed_size.get_seed(seeds, *bucket) } == 0)
            .map(|bucket| self.bucket_begin[bucket+1] - self.bucket_begin[bucket])
            .sum()
    }
}

/// Assign seeds to all non-empty buckets using the W=1 construction,
/// which processes the buckets in the order of increasing indexes, and a single thread.
/// Returns the seeds and the build configuration.
#[inline(always)]
pub(crate) fn build_w1_st<'k, C, SC, SS>(keys: &'k [u64], conf: C, seed_size: SS, seed_chooser: SC)
-> (Box<[SS::VecElement]>, W1BuildConf<'k, C, SS, SC>)
where C: Core, SC: SeedChooser, SS: SeedSize
{
    let (builder, mut seeds) = W1BuildConf::new(keys, conf, seed_size, bucket_begin_st(keys, &conf), seed_chooser);
    let mut tb = W1ThreadBuilder::<C, SC, _>::new(&builder, 0..conf.buckets_num(), 0, &mut seeds);
    tb.build();
    if SC::Core::BUMPING { debug_assert!(tb.finished()); }
    (seeds, builder)
}

/// Assign seeds to all non-empty buckets using the W=1 construction,
/// which processes the buckets in the order of increasing indexes, and up to `threads_num` threads.
/// Returns the seeds and the build configuration.
pub(crate) fn build_w1_mt<'k, C, SC, SS>(keys: &'k [u64], conf: C, seed_size: SS, seed_chooser: SC, threads_num: usize)
 -> (Box<[SS::VecElement]>, W1BuildConf<'k, C, SS, SC>)
where C: Core + Sync, SC: SeedChooser, SS: SeedSize
{
    let threads_num = threads_num.min(rayon::current_num_threads()).min(conf.buckets_num() / 4096).max(1);
    if threads_num == 1 {
        return build_w1_st(keys, conf, seed_size, seed_chooser);
    }
    let bucket_begin = bucket_begin_mt(keys, &conf, threads_num);   // moving down makes program slower
    let chunk_size = SS::VEC_ELEMENT_BIT_SIZE >> seed_size.into().trailing_zeros();
    // keys_per_thread = buckets number / max_threads rounded to multiple of chunk_size
    let buckets_per_thread = ((conf.buckets_num() + (threads_num*chunk_size)/2) / (threads_num*chunk_size)) * chunk_size;
    let seed_words_per_thread = buckets_per_thread * seed_size.into() as usize / SS::VEC_ELEMENT_BIT_SIZE;
    let (builder, mut seeds) = W1BuildConf::new(keys, conf, seed_size, bucket_begin, seed_chooser);
    let mut thread_builders = Vec::with_capacity(threads_num);
    let mut bucket_begin = 0;
    let mut remaining_seeds = &mut seeds[..];
    let gap = gap_for(conf.slice_len() + builder.seed_chooser.extra_shift(seed_size.into()),
        conf.buckets_num(), conf.output_range(builder.seed_chooser.core(), seed_size.into()));
    for _ in 0..threads_num-1 {
        let seeds;
        (seeds, remaining_seeds) = remaining_seeds.split_at_mut(seed_words_per_thread);
        thread_builders.push(W1ThreadBuilder::new(&builder, bucket_begin..bucket_begin+buckets_per_thread, gap, seeds));
        bucket_begin += buckets_per_thread;
    }
    thread_builders.push(W1ThreadBuilder::<C, SC, _>::new(&builder, bucket_begin..conf.buckets_num(), 0, remaining_seeds));
    thread_builders.par_iter_mut().for_each(W1ThreadBuilder::<C, SC, _>::build);
    for next in 1..thread_builders.len() {
        let prev = next-1;
        for bucket in 0..gap {
            let seed = unsafe{ seed_size.get_seed(thread_builders[next].seeds, bucket) } as u16;
            if SC::Core::BUMPING && seed == 0 { continue; }
            for key in &builder.keys[thread_builders[next].bucket_begin[bucket]..thread_builders[next].bucket_begin[bucket+1]] {
                builder.seed_chooser.add_used(&mut thread_builders[prev].used_values, builder.seed_chooser.f(*key, seed, &builder.core));
            }
        }
        thread_builders[prev].buckets_num += gap;
        thread_builders[prev].build();
    }
    if SC::Core::BUMPING { debug_assert!(thread_builders.iter().all(|tb| tb.finished())); }
    drop(thread_builders);
    (seeds, builder)
}

/// Data stored by each thread during the W=1 construction,
/// which processes the buckets in the order of increasing indexes.
// Same cache-line alignment as `ThreadBuilder`; prevents false sharing between threads.
#[cfg_attr(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64",
    ),
    repr(align(128))
)]
#[cfg_attr(
    any(
        target_arch = "arm",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "hexagon",
    ),
    repr(align(32))
)]
#[cfg_attr(target_arch = "m68k", repr(align(16)))]
#[cfg_attr(target_arch = "s390x", repr(align(256)))]
#[cfg_attr(
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "powerpc64",
        target_arch = "arm",
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "hexagon",
        target_arch = "m68k",
        target_arch = "s390x",
    )),
    repr(align(64))
)]
struct W1ThreadBuilder<'k, C: Core, SC: SeedChooser, SS: SeedSize> {
    /// Read-only data shared with the other threads.
    conf: &'k W1BuildConf<'k, C, SS, SC>,

    /// Buckets to process by the thread.
    bucket_begin: &'k [usize],

    /// Index of the next bucket to process.
    bucket_nr: usize,

    /// Number of buckets to process by the thread.
    buckets_num: usize,

    /// Values used by committed choices.
    used_values: SC::UsedValues,

    /// Next value to remove from `used_values`.
    value_to_clear: usize,

    /// Part of the seeds array filled by this thread.
    seeds: &'k mut [SS::VecElement],

    /// Number of slots occupied by values greater than value_to_clear
    occupied_slots: usize,

    /// Index of the first bucket of the thread (bucket indices of the thread
    /// are local; seed evaluators need global ones).
    first_bucket: usize,
}

impl<'k, C: Core, SC: SeedChooser, SS: SeedSize> W1ThreadBuilder<'k, C, SC, SS> {
    /// Constructs the thread with a slice of buckets to process (`buckets`),
    /// the `gap` (number of last buckets not to fill in parallel)
    /// and the slice of `seeds` to fill by this thread.
    pub(crate) fn new(conf: &'k W1BuildConf<'k, C, SS, SC>, buckets: Range<usize>, gap: usize, seeds: &'k mut [SS::VecElement]) -> Self {
        Self {
            used_values: conf.seed_chooser.empty_used_values(),
            conf,
            bucket_nr: 0,
            buckets_num: buckets.len()-gap,
            value_to_clear: 0,
            bucket_begin: &conf.bucket_begin[buckets.start..buckets.end+1],
            seeds,
            occupied_slots: 0,
            first_bucket: buckets.start
        }
    }

    /// Assigns seeds to all non-empty buckets assigned to this thread,
    /// processing the buckets in the order of increasing indexes.
    pub(crate) fn build(&mut self) {
        if !self.find_nonempty() { return; }
        self.value_to_clear = self.slice_begin(self.bucket_nr);
        while self.bucket_nr < self.buckets_num {
            let best_seed = self.best_seed();
            if SC::Core::BUMPING {
                if best_seed != 0 { self.occupied_slots += self.bucket_size(); }
            } else if best_seed == u16::MAX { return; }
            unsafe{ self.conf.seed_size.set_seed(self.seeds, self.bucket_nr, best_seed) };
            self.bucket_nr += 1;
            if !self.find_nonempty() { return; }
            self.clear_used();
        }
    }

    /// Moves `bucket_nr` forward to the first non-empty bucket (and returns `true`)
    /// or to the end (and returns `false`).
    #[inline]
    fn find_nonempty(&mut self) -> bool {
        while self.bucket_nr < self.buckets_num {
            if !self.bucket_is_empty() { return true; }
            self.bucket_nr += 1;
        }
        false
    }

    /// Returns whether the construction was successfully completed.
    #[inline]
    fn finished(&self) -> bool {
        self.bucket_nr == self.buckets_num
    }

    /// Clears used values before `bucket_nr`.
    #[inline]
    pub fn clear_used(&mut self) {
        let end = self.slice_begin(self.bucket_nr);
        while self.value_to_clear != end {
            self.occupied_slots -= self.conf.seed_chooser.used_at(&self.used_values, self.value_to_clear) as usize;
            self.conf.seed_chooser.clear_used(&mut self.used_values, self.value_to_clear);
            self.value_to_clear += 1;
        }
    }

    /// Returns the minimal possible value of the first key in the given non-empty bucket.
    #[inline]
    fn slice_begin(&self, non_empty_bucket: usize) -> usize {
        self.conf.core.slice_begin(self.conf.keys[self.bucket_begin[non_empty_bucket]])
    }

    /// Returns the best seed for the given bucket (`0` means that the bucket is bumped).
    #[inline(always)]
    fn best_seed(&mut self) -> u16 {
        if self.conf.seed_chooser.w1_overfilled(self.occupied_slots, self.conf.core.slice_len()) { return 0; }
        let keys = &self.conf.keys[self.bucket_begin[self.bucket_nr]..self.bucket_begin[self.bucket_nr+1]];
        SC::best_seed(self, keys, self.first_bucket + self.bucket_nr)
    }

    /// Returns `true` if the given `bucket_nr` is empty (contains no keys).
    #[inline]
    pub(crate) fn bucket_is_empty(&self) -> bool {
        self.bucket_begin[self.bucket_nr+1] == self.bucket_begin[self.bucket_nr]
    }

    /// Returns `true` if the given `bucket_nr` is empty (contains no keys).
    #[inline]
    pub(crate) fn bucket_size(&self) -> usize {
        self.bucket_begin[self.bucket_nr+1] - self.bucket_begin[self.bucket_nr]
    }
}

/// [`BuildingState`] implementation for [`W1ThreadBuilder`];
/// the window of the W=1 construction contains only the bucket being processed.
impl<'k, C: Core, SC: SeedChooser, SS: SeedSize> BuildingState for W1ThreadBuilder<'k, C, SC, SS> {
    type Core = C;

    type SeedChooser = SC;

    #[inline(always)]
    fn core(&self) -> Self::Core {
        self.conf.core
    }

    #[inline(always)]
    fn bits_per_seed(&self) -> u8 {
        self.conf.seed_size.into()
    }

    #[inline(always)]
    fn first_bucket_in_window(&self) -> usize {
        self.first_bucket + self.bucket_nr
    }

    #[inline(always)]
    fn used_values(&mut self) -> &mut <Self::SeedChooser as SeedChooserConf>::UsedValues {
        &mut self.used_values
    }

    #[inline(always)]
    fn seed_chooser(&self) -> &Self::SeedChooser {
        &self.conf.seed_chooser
    }
}
