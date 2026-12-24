use sortsize_core::CancellationToken;
use sortsize_core::inventory_contract::MemoryMode;
use sortsize_core::resources::{Governor, native_memory};
use sortsize_store::Durability;
use sortsize_store::direct_snapshot;
use sortsize_store::inventory::{Error, Store};
use sortsize_store::scan_trace::TraceHandle;
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

enum OpenRoute {
    Readonly,
    Reopen,
    Snapshot(tempfile::TempDir),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("inventory directory or snapshot required")?,
    );
    let route = args.next().ok_or("readonly|reopen|snapshot")?;
    let open = match route.to_str() {
        Some("readonly") => OpenRoute::Readonly,
        Some("reopen") => OpenRoute::Reopen,
        Some("snapshot") => OpenRoute::Snapshot(tempfile::tempdir()?),
        _ => return Err("readonly|reopen|snapshot".into()),
    };
    let delay = Duration::from_millis(
        args.next()
            .ok_or("delay from integrity phase start in milliseconds")?
            .to_string_lossy()
            .parse()?,
    );
    if args.next().is_some() || delay > Duration::from_secs(5) {
        return Err("delay must be between 0 and 5000 milliseconds".into());
    }

    let governor = Governor::global();
    governor.configure(MemoryMode::Auto, native_memory());
    governor.set_byte_limit(Some(128 * 1024 * 1024));
    let before = governor.usage();
    let trace = TraceHandle::requested().ok_or("set BUNNY_SCAN_PROGRESS_TRACE=1")?;
    let worker_trace = trace.clone();
    let cancel = CancellationToken::default();
    let worker_cancel = cancel.clone();
    let worker = thread::spawn(move || {
        let _binding = worker_trace.bind_current_thread();
        let result = match open {
            OpenRoute::Readonly => Store::certify_readonly(&path, &worker_cancel).map(drop),
            OpenRoute::Reopen => {
                Store::reopen_cancellable(&path, Durability::Retained, &worker_cancel).map(drop)
            }
            OpenRoute::Snapshot(scratch) => {
                direct_snapshot::load(&path, scratch.path(), 512 * 1024 * 1024, &worker_cancel)
                    .map(drop)
            }
        };
        let interrupted = matches!(
            &result,
            Err(Error::Sql(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::OperationInterrupted
        );
        let error = result.err();
        (interrupted, error, Instant::now())
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let observed = loop {
        let sample = trace.read();
        if sample.valid
            && sample.phase == "integrity_check"
            && u128::from(sample.phase_elapsed_ns) >= delay.as_nanos()
        {
            break Some(sample);
        }
        if worker.is_finished() || Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(1));
    };
    let requested = Instant::now();
    cancel.cancel();
    let (interrupted, error, released) = worker.join().map_err(|_| "integrity worker panicked")?;
    let active = observed.ok_or_else(|| {
        format!("integrity phase did not reach the requested cancellation point: {error:?}")
    })?;
    let after = governor.usage();
    let elapsed = released
        .checked_duration_since(requested)
        .ok_or("integrity finished before the cancellation request")?;

    if !interrupted || before.categories != after.categories {
        return Err(format!("SQLite interruption or lease check failed: {error:?}").into());
    }
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    println!(
        "{}",
        serde_json::json!({
            "route": route.to_string_lossy(),
            "byte_limit": after.limits.bytes,
            "requested_phase_delay_ms": delay.as_millis(),
            "observed_phase_elapsed_ms": active.phase_elapsed_ns as f64 / 1_000_000.0,
            "cancel_to_release_ms": elapsed_ms,
            "sqlite_interrupted": interrupted,
            "memory_released": true,
            "target_lt_100_ms": elapsed_ms < 100.0,
        })
    );
    Ok(())
}
