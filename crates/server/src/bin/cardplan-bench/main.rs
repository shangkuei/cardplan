//! `cardplan-bench`: loads a seeded data set into a new database and measures the
//! server's response times on it, in process. `scripts/bench.sh` runs it in a container
//! with fixed CPU and memory limits.

mod client;
mod fixture;
mod measure;
mod stats;

use cardplan_server::api;
use cardplan_server::app::plugins;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::token;
use cardplan_server::app::write::App;
use cardplan_server::store::{AdminStore, Reads, SqliteStore};
use client::Client;
use measure::Runs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: cardplan-bench --db PATH [--seed N] [--cards N] [--iterations N]
                      [--heavy N] [--warmup N] [--json FILE]

Creates the database at PATH (which must not exist), loads the seeded data set of
--cards cards (default 10000) and measures each item --iterations times (default 1000)
after --warmup untimed runs (default 50); the backfill and the index rebuild, which
each touch every card, run --heavy times (default 5) after one untimed run. Prints the
results table and writes it as JSON to --json. Exits 1 when an item misses its limit,
2 on an error.";

/// The build profile, which the report names: only a release build gives comparable times.
const PROFILE: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "release"
};

/// The busy timeout `cardplan-server` opens its store with (its `BUSY_TIMEOUT`); keep
/// the two the same.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
struct Args {
    db: PathBuf,
    seed: u64,
    cards: usize,
    runs: Runs,
    json: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut db = None;
    let mut json = None;
    let mut seed = 1u64;
    let mut cards = 10_000usize;
    let mut runs = Runs {
        iterations: 1_000,
        heavy: 5,
        warmup: 50,
    };
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let whole = || format!("{flag} needs a whole number, not {value}");
        let number = || value.parse::<usize>().map_err(|_| whole());
        match flag.as_str() {
            "--db" => db = Some(PathBuf::from(value)),
            "--json" => json = Some(PathBuf::from(value)),
            "--seed" => seed = value.parse::<u64>().map_err(|_| whole())?,
            "--cards" => cards = number()?,
            "--iterations" => runs.iterations = number()?,
            "--heavy" => runs.heavy = number()?,
            "--warmup" => runs.warmup = number()?,
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    if cards < 1_000 {
        return Err("--cards must be at least 1000".to_owned());
    }
    if runs.iterations == 0 || runs.heavy == 0 {
        return Err("--iterations and --heavy must be at least 1".to_owned());
    }
    Ok(Args {
        db: db.ok_or("--db is required")?,
        seed,
        cards,
        runs,
        json,
    })
}

/// The CPU and memory limits of the cgroup the process runs in, as the kernel reports
/// them (cgroup v2, then v1); `None` where there is no such file.
fn limits() -> String {
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_owned())
    };
    let cpu = read("/sys/fs/cgroup/cpu.max").or_else(|| {
        let quota = read("/sys/fs/cgroup/cpu/cpu.cfs_quota_us")?;
        let period = read("/sys/fs/cgroup/cpu/cpu.cfs_period_us")?;
        Some(format!("{quota} {period}"))
    });
    let memory = read("/sys/fs/cgroup/memory.max")
        .or_else(|| read("/sys/fs/cgroup/memory/memory.limit_in_bytes"));
    let threads = std::thread::available_parallelism().map_or(0, usize::from);
    format!(
        "cgroup cpu quota/period: {}; memory limit bytes: {}; available parallelism: {threads}",
        cpu.as_deref().unwrap_or("unknown"),
        memory.as_deref().unwrap_or("unknown"),
    )
}

async fn run(args: Args) -> Result<bool, String> {
    if args.db.exists() {
        return Err(format!("{} already exists", args.db.display()));
    }
    let limits = limits();
    eprintln!("{limits}; {PROFILE} build on {}", std::env::consts::ARCH);
    if cfg!(debug_assertions) {
        eprintln!("cardplan-bench: a debug build; its times are not comparable to the limits");
    }
    let store = SqliteStore::open(&args.db, BUSY_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    store.migrate().await.map_err(|e| e.to_string())?;
    let owner = token::bootstrap(&store, "bench")
        .await
        .map_err(|e| e.to_string())?
        .token;
    let read = store.read().await.map_err(|e| e.to_string())?;
    let registry = plugins::registry(&read, plugins::enabled())
        .await
        .map_err(|e| e.to_string())?;
    drop(read);
    let secret = Secret::new("bench-secret-".repeat(4)).ok_or("the bench secret is too short")?;
    let app = Arc::new(App::with_registry(store.clone(), secret, registry));
    let client = Client {
        router: api::router(app),
        token: owner,
    };

    let data = fixture::dataset(args.seed, args.cards);
    let started = Instant::now();
    fixture::load(&client, store.pool(), &data).await?;
    eprintln!(
        "loaded {} cards in {} plans (seed {}) in {:.1} s",
        data.cards(),
        data.plans.len(),
        args.seed,
        started.elapsed().as_secs_f64()
    );

    let items = measure::all(&client, &store, &data, args.runs).await?;
    let rows = measure::json(&items);
    print!("{}", measure::table(&rows));
    if let Some(path) = &args.json {
        let report = serde_json::json!({
            "seed": args.seed,
            "cards": data.cards(),
            "limits": limits,
            "profile": PROFILE,
            "arch": std::env::consts::ARCH,
            "iterations": args.runs.iterations,
            "heavy": args.runs.heavy,
            "warmup": args.runs.warmup,
            "items": rows,
        });
        std::fs::write(path, format!("{report:#}\n"))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(items.iter().all(measure::Item::met))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("cardplan-bench: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("cardplan-bench: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn defaults_measure_ten_thousand_cards_a_thousand_times() {
        let parsed = args(&["--db", "x.db"]).unwrap();
        assert_eq!(parsed.cards, 10_000);
        assert_eq!(parsed.seed, 1);
        assert_eq!(parsed.runs.iterations, 1_000);
        assert_eq!(parsed.db, PathBuf::from("x.db"));
    }

    #[test]
    fn bad_flags_are_refused() {
        assert!(args(&[]).is_err());
        assert!(args(&["--db"]).is_err());
        assert!(args(&["--db", "x", "--cards", "10"]).is_err());
        assert!(args(&["--db", "x", "--iterations", "0"]).is_err());
        assert!(args(&["--db", "x", "--seed", "-1"]).is_err());
        assert!(args(&["--db", "x", "--what", "1"]).is_err());
    }

    /// A small data set loads through the API and every item measures with successful
    /// answers only.
    #[tokio::test]
    async fn a_small_run_loads_and_measures_with_no_failures() {
        let dir = std::env::temp_dir().join(format!("cardplan-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let json = dir.join("report.json");
        let parsed = Args {
            db: dir.join("bench.db"),
            seed: 2,
            cards: 1_000,
            runs: Runs {
                iterations: 8,
                heavy: 1,
                warmup: 1,
            },
            json: Some(json.clone()),
        };
        // Limits may or may not be met on a test machine; only failures matter here.
        run(parsed).await.unwrap();
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        let items = report["items"].as_array().unwrap();
        assert_eq!(items.len(), 9);
        for item in items {
            assert_eq!(item["failures"], serde_json::json!({}), "{item}");
            assert!(item["runs"].as_u64().unwrap() >= 1, "{item}");
        }
        assert_eq!(report["cards"], 1_000);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
