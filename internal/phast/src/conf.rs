use std::str::FromStr;

use clap::{Parser, Subcommand, ValueEnum};
use ph::{fmph::Bits8, phast::{Generic, ProdOfValues, ProdOfValuesKEvalW1, RandomPlacement, SeedChooserConf, SeedOnly, SeedOnlyK, Turbo, Weights, bucket_size_normalization_multiplier}, seeds::{BitsFast, SeedSize}, utils::verify_partial_kphf};

use crate::{benchmark::{Result, benchmark}, function::{Function, PartialFunction}, optim::{Cost, CostFn, DeltaWeightsCost, PerfectLog0Cost, PerfectLog1Cost, PerfectLogCost, PerfectProdAndWeightsCost, PerfectProdAndWeightsCost6, PerfectProdK4AndWeightsCost6, PerfectProdKAndWeightsCost, PerfectProdKAndWeightsCost6, PerfectProdKCost, ProdOfValuesCost, WGenericProdOfValues, WeightsCost, WeightsCost4, WeightsCost6}, partial::{partial, partial_w1, partialml}};

use optimize::{Minimizer, NelderMeadBuilder};
use ndarray::{Array, ArrayView1};
use rayon::{current_num_threads, iter::{IntoParallelIterator, ParallelIterator}};

use minuit2::MnSimplex;

#[allow(non_camel_case_types)]
//#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
#[derive(Subcommand, Clone, Copy)]
pub enum Method {
    /// PHast
    phast,

    /// PHast
    phast2,

    /// PHast without bumping
    nbphast,

    /// PHast+ with wrapping
    pluswrap {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=7))]
        multiplier: u8
    },

    /// PHast+ with wrapping, seed evaluating by sum, and building last level using regular PHast
    pluswrap2sum {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=7))]
        multiplier: u8
    },

    /// PHast+ with wrapping, seed evaluating by product, and building last level using regular PHast
    pluswrap2 {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=5))]
        multiplier: u8
    },

    /// PHast+ with building last level using regular PHast
    plus,

    /// k-perfect PHast
    perfect,

    /// k-perfect PHast with logarithmic seed evaluation
    perfectlog,

    /// k-perfect PHast with logarithmic seed evaluation and window_weight=0
    perfectlog0,

    /// k-perfect PHast with logarithmic seed evaluation and window_weight=1
    perfectlog1,

    /// Optimize weights for selecting buckets by PHast
    optphast,

    /// Optimize weights for selecting buckets by PHast, using delta encoding
    optphastdelta,

    /// Optimize weights for selecting buckets by PHast, using "4" encoding
    optphast4,

    /// Optimize weights for selecting buckets by PHast, using "6" encoding
    optphast6,

    /// Optimize weights for selecting buckets by PHast+ with wrapping
    optpluswrap {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        multiplier: u8
    },

    /// Optimize weights for selecting buckets by PHast+ with wrapping, using "6" encoding
    optpluswrap6 {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        multiplier: u8
    },

    /// Optimize weights for selecting buckets by PHast+ with wrapping and product based seed evaluation
    optplusprodwrap {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        multiplier: u8
    },

    /// Optimize weights for selecting buckets by PHast+ with wrapping and product based seed evaluation, delta
    optplusprodwrap6 {
        #[arg(default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        multiplier: u8
    },

    /// Optimize weights for selecting buckets by PHast+
    optplus,

    /// Optimize weights for selecting buckets by PHast+, delta
    optplus6,

    /// Optimize seed evaluation in perfectlog
    optperfectlog,

    /// Optimize seed evaluation in perfectlog with window_weight=0
    optperfectlog0,

    /// Optimize seed evaluation in perfectlog with window_weight=1
    optperfectlog1,

    /// Optimize seed evaluation in perfectlog with free_values_weight=1
    optprod,

    /// Optimize parameters for selecting buckets and seeds at once, using "6" encoding
    optall6,

    /// Optimize parameters for selecting buckets and seeds at once
    optall,

    /// Optimize parameters for selecting buckets and seeds (4 parameters) at once
    optfull,

    optwgenprod,

    /// Do nothing
    none
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Method::phast => write!(f, "PHast"),
            Method::phast2 => write!(f, "PHast2"),
            Method::nbphast => write!(f, "PHast without bumping"),
            Method::pluswrap { multiplier } => write!(f, "PHast+wrap {multiplier}"),
            Method::pluswrap2sum { multiplier } => write!(f, "PHast2+wrap {multiplier}"),
            Method::pluswrap2 { multiplier } => write!(f, "PHast2Prod+wrap {multiplier}"),
            Method::plus => write!(f, "PHast+"),
            Method::perfect => write!(f, "Perfect"),
            Method::perfectlog => write!(f, "Perfect with: log(f(x) - minimum sum + value_shift) - free_values_weight * log(free(f(x)+free_shift))"),
            Method::perfectlog0 => write!(f, "Perfect with: log(f(x) - minimum in bucket + value_shift) - free_values_weight * log(free(f(x)+free_shift))"),
            Method::perfectlog1 => write!(f, "Perfect with: log(f(x) - minimum in window + value_shift) - free_values_weight * log(free(f(x)+free_shift))"),
            Method::optphast => write!(f, "Optimize PHast weights"),
            Method::optphastdelta => write!(f, "Optimize PHast weights (delta)"),
            Method::optphast4 => write!(f, "Optimize PHast weights (4)"),
            Method::optphast6 => write!(f, "Optimize PHast weights (6)"),
            Method::optpluswrap { multiplier } => write!(f, "Optimize PHast+wrap {multiplier} weights"),
            Method::optpluswrap6 { multiplier } => write!(f, "Optimize PHast+wrap {multiplier} weights (6)"),
            Method::optplusprodwrap { multiplier } => write!(f, "Optimize PHastProd+wrap {multiplier} weights"),
            Method::optplusprodwrap6 { multiplier } => write!(f, "Optimize PHastProd+wrap {multiplier} weights (6)"),
            Method::optplus => write!(f, "Optimize PHast+ weights"),
            Method::optplus6 => write!(f, "Optimize PHast+ weights (6)"),
            Method::optperfectlog => write!(f, "Optimize seed evaluation in perfectlog"),
            Method::optperfectlog0 => write!(f, "Optimize seed evaluation in perfectlog with window_weight=0"),
            Method::optperfectlog1 => write!(f, "Optimize seed evaluation in perfectlog with window_weight=1"),
            Method::optprod => write!(f, "Optimize seed evaluation in ProdOfValues"),
            Method::optall6 => write!(f, "Optimize parameters for selecting buckets and seeds (6)"),
            Method::optall => write!(f, "Optimize parameters for selecting buckets and seeds"),
            Method::optfull => write!(f, "Optimize parameters for selecting buckets and seeds (4 parameters)"),
            Method::optwgenprod => write!(f, "Optimize WGenericProdOfValues"),
            Method::none => write!(f, "Do nothing"),
        }
    }
}

pub const CSV_HEADER: &'static str = "keys_num method k bits/seed bucket_size100 slice threads seed bits/key bumped_% range_overhead_% build_ns/key query_ns/key";

#[derive(Clone, Copy, PartialEq)]
pub enum BucketSize {
    Size100(u32),
    Turbo
}

impl FromStr for BucketSize {
    type Err = String;
    
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let sl = s.to_lowercase();
        Ok(if sl == "t" || sl == "turbo" {
            BucketSize::Turbo
        } else {
            BucketSize::Size100(s.parse()
                .map_err(|_| "Expected number or 't'".to_string())?)
        })
    }
}

impl std::fmt::Display for BucketSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BucketSize::Size100(v) => std::fmt::Display::fmt(&(*v as f64 / 100.0), f),
            BucketSize::Turbo => write!(f, "4 (turbo)"),
        }
    }
}

impl Into<u32> for BucketSize {
    fn into(self) -> u32 {
        match self {
            BucketSize::Size100(v) => v,
            BucketSize::Turbo => 400,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Optimizer {
    /// Nelder Mead
    #[clap(alias = "nm")]
    NelderMead,
    /// Bounded Nelder Mead
    #[clap(alias = "bnm")]
    BoundedNelderMead,
    /// Particle Swarm
    #[clap(alias = "pso")]
    ParticleSwarm,
}

impl std::fmt::Display for Optimizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", match *self {
                Optimizer::NelderMead => "Nelder Mead",
                Optimizer::BoundedNelderMead => "Bounded Nelder Mead",
                Optimizer::ParticleSwarm => "Particle Swarm",
            }
        )
    }
}


#[derive(Parser)]
#[command(author="Piotr Beling", version, about, long_about = None)]
/// Minimal perfect hashing benchmark.
pub struct Conf {
    /// Method to run
    #[command(subcommand)]
    pub method: Method,

    /// Number of bits to store seed of each bucket (0 for turbo)
    #[arg(short='s', default_value_t = 8, value_parser = clap::value_parser!(u8).range(0..16))]
    pub bits_per_seed: u8,

    /// Expected number of keys per bucket multiplied by 100
    #[arg(short='b')]
    pub bucket_size: Option<BucketSize>,

    /// Do not adjust the bucket size to the given k
    #[arg(short='B', default_value_t = false)]
    pub explicit_b: bool,

    /// Desired loading factor * 1000
    #[arg(short='a', long, default_value_t = 1000, value_parser = clap::value_parser!(u16).range(1..))]
    pub alpha: u16,

    /// Number of times to perform evaluation (over all keys) test
    #[arg(short='e', long, default_value_t = 1)]
    pub evaluations: u32,

    /// Whether to check the validity of built MPHFs
    #[arg(short='v', long, default_value_t = false)]
    pub verify: bool,

    /// The number of random keys to use
    #[arg(short='n', long, default_value_t = 1_000_000)]
    pub keys_num: u32,

    /// Whether to use multiple threads
    #[arg(short='j', long, default_value_t = false)]
    pub multiple_threads: bool,

    /// k for k-Perfect function
    #[arg(short, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    pub k: u16,

    /// Cooling time before measuring construction or query time, in milliseconds
    #[arg(short='c', long, default_value_t = 200)]
    pub cooling: u16,

    /// Whether to build only one level
    #[arg(short='1', long, default_value_t = false)]
    pub one: bool,

    /// Whether to build with window of size 1
    #[arg(long, default_value_t = false)]
    pub w1: bool,

    /// Whether to build partial function with multiple levels
    #[arg(short='m', long="ml", default_value_t = false, conflicts_with = "one")]
    pub multi_level: bool,

    /// Number of iterations done by optimization (50 if 0) commands or number of times to perform the construction (1 if 0)
    #[arg(short='i', long, default_value_t = 0)]
    pub iters: u32,

    /// Slice length or 0 for auto
    #[arg(short='l', long, default_value_t = 0)]
    pub slice_len: u16,

    /// Print output in CSV format
    #[arg(long, default_value_t = false)]
    pub csv: bool,

    /// Print CSV header
    #[arg(long, default_value_t = false)]
    pub head: bool,

    /// Print less, only average.
    #[arg(long, default_value_t = false)]
    pub less: bool,

    /// Numerical optimization algorithm to use
    #[arg(short='o', long, value_enum, default_value_t = Optimizer::NelderMead)]
    pub optimizer: Optimizer,

    /// Sample size for numerical optimization 
    #[arg(long, aliases=["ss", "sample"], default_value_t = 96)]
    pub sample_size: u32,

    /// A seed that affects the set of randomly generated keys
    #[arg(long, aliases=["random-seed"], default_value_t = 0)]
    pub seed: u32,
}

impl Conf {
    pub fn optimization_iters(&self) -> u32 {
        if self.iters == 0 { 50 } else { self.iters }
    }

    pub fn tries(&self) -> u32 {
        if self.iters == 0 { 1 } else { self.iters }
    }

    pub fn many_tries(&self) -> bool {
        self.iters > 1
    }

    pub fn minimum_range(&self) -> u32 {
        self.keys_num.div_ceil(self.k as u32)
    }

    pub fn bucket_size(&self) -> BucketSize {
        match self.bucket_size {
            Some(b) if self.explicit_b || self.k == 1 => b,
            Some(b) => BucketSize::Size100((Into::<u32>::into(b) as f64 * bucket_size_normalization_multiplier(self.k)) as u32),
            None => BucketSize::Size100(ph::phast::bits_per_seed_to_100_bucket_size_k(self.bits_per_seed, self.k))
        }
    }

    pub fn is_turbo(&self) -> bool {
        self.bucket_size == Some(BucketSize::Turbo)
    }

    pub fn keys_for_seed(&self, seed: u32) -> Box<[u64]> {
        butils::XorShift64(self.seed as u64 + seed as u64).take(self.keys_num as usize).collect()
    }

    pub fn params<SS>(&self, seed_size: SS, bucket_size100: u32) -> ph::phast::Conf<SS, Generic> {
        ph::phast::Conf {
            seed_size,
            core_conf: Generic::with_psl(bucket_size100, self.slice_len),
            hasher: Default::default(),
            loading_factor_1000: self.alpha
        }
    }

    pub fn params_random<SS>(&self, seed_size: SS, bucket_size100: u32) -> ph::phast::Conf<SS, Generic<RandomPlacement>> {
        ph::phast::Conf {
            seed_size,
            core_conf: Generic::with_psl(bucket_size100, self.slice_len),
            hasher: Default::default(),
            loading_factor_1000: self.alpha
        }
    }

    pub fn params_turbo(&self) -> ph::phast::Conf<Bits8, Turbo> {
        ph::phast::Conf {
            seed_size: Bits8,
            core_conf: Turbo::with_psl(self.slice_len),
            hasher: Default::default(),
            loading_factor_1000: self.alpha
        }
    }

    pub fn threads(&self) -> usize { if self.multiple_threads { current_num_threads() } else { 1 } }

    /// Whether the configuration supports CSV output
    pub fn support_csv(&self) -> bool {
        match self.method {
            Method::optphast|Method::optplus|Method::optpluswrap { multiplier: _ } => false,
            _ => true
        }
    }

    pub fn print_csv(&self) {
        print!("{} {} {} {} {} {} {}",
            self.keys_num, self.method.to_string().replace(" ", "_"),
            self.k, self.bits_per_seed, Into::<u32>::into(self.bucket_size()), self.slice_len, self.threads())
    }

    pub fn run<F, B>(&self, build: B)
        where F: Function, B: Fn(&[u64]) -> F
    {
        let mut total = Result::default();
        for try_nr in 1..=self.tries() {
            let keys = self.keys_for_seed(try_nr);
            let (f, build_time) = benchmark(|| build(&keys));
            if self.verify {
                verify_partial_kphf(self.k, f.output_range(), &keys, |key| Some(f.get(**key)));
            }
            let evaluation_time = if self.evaluations > 0 {
                benchmark(|| for _ in 0..self.evaluations { f.get_all(&keys) }).1
            } else { Default::default() };
            let result = Result {
                size_bytes: f.size_bytes(),
                build_time,
                evaluation_time,
                bumped_keys: 0,
                bumpless_builds: 1,
                range: f.output_range(),
                levels: f.levels()
            };
            result.print_try(try_nr, self);
            total += result;
        }
        total.print_avg(self);
    }

    pub fn runp<F, B>(&self, build: B)
        where F: PartialFunction, B: Fn(&[u64]) -> F
    {
        let mut total = Result::default();
        for try_nr in 1..=self.tries() {
            let keys = self.keys_for_seed(try_nr);
            let (f, build_time) = benchmark(|| build(&keys));
            if self.verify {
                verify_partial_kphf(self.k, f.output_range(), &keys, |key| f.get(**key));
            }
            let evaluation_time = if self.evaluations > 0 {
                benchmark(|| for _ in 0..self.evaluations { f.get_all(&keys) }).1
            } else { Default::default() };
            //let mut max_value = 0;
            let mut assigned_keys = 0;
            for key in keys {
                let v = f.get(key);
                if let Some(_) = v {
                    assigned_keys += 1;
                    //if v > max_value { max_value = v; }
                }
            }
            let result = Result {
                size_bytes: f.size_bytes(),
                build_time,
                evaluation_time,
                bumped_keys: self.keys_num as usize - assigned_keys,
                bumpless_builds: (self.keys_num as usize == assigned_keys) as u32,
                range: f.output_range(),
                levels: f.levels()
            };
            /*let range = f.output_range();
            if max_value+1 != range {
                print!(", real range = {}", max_value+1)
            }*/
            result.print_try(try_nr, self);
            total += result;
        }
        total.print_avg(self);
    }

    /// Runs the benchmark of a partial function built by `partial`, or by `partialml` if the multi-level flag is set.
    pub fn run_partial_w1<SS: SeedSize, SC: SeedChooserConf>(&self, seed_size: SS, seed_chooser: SC) {
        let bucket_size100: u32 = self.bucket_size().into();
        let threads_num = self.threads();
        if self.multi_level {
            //self.runp(|keys| partial_w1(keys, self.params(seed_size, bucket_size100), threads_num, seed_chooser.clone()))
            unimplemented!("multi_level for W=1")
        } else {
            self.runp(|keys| partial_w1(keys, self.params(seed_size, bucket_size100), threads_num, seed_chooser.clone()))
        }
    }

    /// Runs the benchmark of a partial function built by `partial`, or by `partialml` if the multi-level flag is set.
    pub fn run_partial<SS: SeedSize, SC: SeedChooserConf>(&self, seed_size: SS, seed_chooser: SC) {
        let bucket_size100: u32 = self.bucket_size().into();
        let threads_num = self.threads();
        if self.multi_level {
            self.runp(|keys| partialml(keys, self.params(seed_size, bucket_size100), threads_num, seed_chooser.clone()))
        } else {
            self.runp(|keys| partial(keys, self.params(seed_size, bucket_size100), threads_num, seed_chooser.clone()))
        }
    }

    pub fn run_partial_prod<SS: SeedSize>(&self, seed_size: SS) {
        if self.k == 1 {
            if self.w1 {
                //self.run_partial_w1(seed_size, SeedOnly())
            } else {
                self.run_partial(seed_size, SeedOnly(ProdOfValues))
            }
        } else {
            if self.w1 {
                self.run_partial_w1(seed_size, SeedOnlyK::with_evaluator(self.k, ProdOfValuesKEvalW1))
            } else {
                self.run_partial(seed_size, SeedOnlyK::with_evaluator(self.k, ProdOfValues))
            }
        }
    }

    /// Runs the benchmark of a complete function built by `build` with the generic core and given seed size.
    pub fn run_of<SS: SeedSize, SC: SeedChooserConf, F, B>(&self, build: B, seed_size: SS, seed_chooser: SC)
        where F: Function, B: Fn(&[u64], ph::phast::Conf<SS, Generic>, usize, SC) -> F
    {
        self.run(|keys| build(keys, self.params(seed_size, self.bucket_size().into()), self.threads(), seed_chooser.clone()))
    }

    /// Runs the benchmark of a complete function built by `build` with the turbo core configuration.
    pub fn run_turbo<SC: SeedChooserConf, F, B>(&self, build: B, seed_chooser: SC)
        where F: Function, B: Fn(&[u64], ph::phast::Conf<Bits8, Turbo>, usize, SC) -> F
    {
        self.run(|keys| build(keys, self.params_turbo(), self.threads(), seed_chooser.clone()))
    }

    /// Returns the slice length that the construction (e.g. `Partial`) uses for the given `seed_chooser`,
    /// i.e. the one implied by the output range resulting from the desired loading factor (`alpha`).
    ///
    /// `seed_chooser` selects its parameters (e.g. a row of a tuning table, see `SeedOnlyK`) depending
    /// on the slice length, so this must be the value that [`SeedChooserConf::f_core_lf`] passes to
    /// [`SeedChooserConf::slice_len`]; otherwise the optimization would measure and tune different
    /// parameters than those used by the construction.
    pub fn slice_len<SC: SeedChooserConf>(&self, seed_chooser: &SC) -> u16 {
        seed_chooser.slice_len(seed_chooser.output_range(self.keys_num as usize, self.alpha), self.bits_per_seed, self.slice_len)
    }

    pub fn phast_conf(&self) -> ph::phast::Conf<BitsFast, Generic, ()> {
        ph::phast::Conf {
            seed_size: BitsFast(self.bits_per_seed),
            core_conf: Generic::with_psl(self.bucket_size().into(), self.slice_len),
            hasher: (),
            loading_factor_1000: self.alpha,
        }
    }

    pub fn par_eval<F: Fn(&mut [u64]) -> usize + Sync>(&self, f: F) -> usize {
        (0..self.sample_size).into_par_iter().map(|i| {
            f(&mut self.keys_for_seed(200+i))
        }).sum()
    }

    pub fn optimize<CF: CostFn>(&self, cost: CF) {
        println!("{} optimization steps with {}", self.optimization_iters(), self.optimizer);
        let mut cost = Cost::new(self, cost);
        match self.optimizer {
            Optimizer::NelderMead => {
                let nm = NelderMeadBuilder::default()
                    .maxiter(self.optimization_iters() as usize) 
                    .ulps(128)
                    .build()
                    .unwrap();
                nm.minimize(
                    |x: ArrayView1<f64>| cost.eval(x.as_slice().unwrap()) as f64,
                    Array::from_vec(cost.init()).view());
                //cost.print(ans.as_slice().unwrap());
            },
            Optimizer::ParticleSwarm => {
                use argmin::{solver::particleswarm::ParticleSwarm};
                let pso: ParticleSwarm<Vec<f64>, f64, _> = ParticleSwarm::new(cost.bounds(), 40);
                let executor = argmin::core::Executor::new(cost, pso).configure(|state|
                    state
                        // Set initial parameters (depending on the solver,
                        // this may be required)
                        //.param(args)
                        // Set maximum iterations to 10
                        // (optional, set to `std::u64::MAX` if not provided)
                        .max_iters(self.optimization_iters() as u64)
                        // Set target cost. The solver stops when this cost
                        // function value is reached (optional)
                        //.target_cost(0.0)
                );
                let mut res = executor.run().unwrap();
                println!("{}", res);
                cost = res.problem.take_problem().unwrap();
            },
            Optimizer::BoundedNelderMead => {
                let mut mn = MnSimplex::new().max_fcn(self.optimization_iters() as usize);
                for (index, (value, (mut name, lo, up, prec))) in cost.init().into_iter().zip(cost.params()).enumerate() {
                    let error = 0.1f64.powi(prec as i32);
                    let name_buf;
                    if name.is_empty() { name_buf = index.to_string(); name = &name_buf; }
                    mn = match (lo, up) {
                        (crate::optim::Constrain::Weak(_), crate::optim::Constrain::Weak(_)) => mn.add(name, value, error),
                        (crate::optim::Constrain::Weak(_), crate::optim::Constrain::Strong(upper)) => mn.add_upper_limited(name, value, error, upper),
                        (crate::optim::Constrain::Strong(lower), crate::optim::Constrain::Weak(_)) => mn.add_lower_limited(name, value, error, lower),
                        (crate::optim::Constrain::Strong(lower), crate::optim::Constrain::Strong(upper)) => mn.add_limited(name, value, error, lower, upper),
                    }
                }
                print!("{}", mn.minimize(&|x: &[f64]| cost.eval(x) as f64));
            }
        }
        cost.print_best();
    }

    pub fn optimize_weights<SC: SeedChooserConf<BucketEvaluator = Weights>>(&self, seed_chooser: SC) {
        self.optimize(WeightsCost(seed_chooser));
    }

    pub fn optimize_weights_delta<SC: SeedChooserConf<BucketEvaluator = Weights>>(&self, seed_chooser: SC) {
        self.optimize(DeltaWeightsCost(seed_chooser));
    }

    pub fn optimize_weights4<SC: SeedChooserConf<BucketEvaluator = Weights>>(&self, seed_chooser: SC) {
        self.optimize(WeightsCost4(seed_chooser));
    }

    pub fn optimize_weights6<SC: SeedChooserConf<BucketEvaluator = Weights>>(&self, seed_chooser: SC) {
        self.optimize(WeightsCost6(seed_chooser));
    }


    pub fn optimize_perfectlog(&self) {
        self.optimize(PerfectLogCost)
    }

    pub fn optimize_perfectlog0(&self) {
        self.optimize(PerfectLog0Cost);
    }

    pub fn optimize_perfectlog1(&self) {
        self.optimize(PerfectLog1Cost);
    }

    pub fn optimize_prod(&self) {
        if self.k == 1 {
            self.optimize(ProdOfValuesCost)
        } else {
            self.optimize(PerfectProdKCost);
        }
    }

    pub fn optimize_all6(&self) {
        if self.k == 1 {
            self.optimize(PerfectProdAndWeightsCost6);
        } else {
            self.optimize(PerfectProdKAndWeightsCost6);
        }
    }

    pub fn optimize_all(&self) {
        if self.k == 1 {
            self.optimize(PerfectProdAndWeightsCost);
        } else {
            self.optimize(PerfectProdKAndWeightsCost);
        }
    }

    pub fn optimize_fullk(&self) {
        self.optimize(PerfectProdK4AndWeightsCost6);
    }

    pub fn optimize_wgenericprod(&self) {
        self.optimize(WGenericProdOfValues([181.0, 177.0, 108.0, 80.0]));
    }
}