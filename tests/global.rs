use rustlog::{InitError, Level, LevelFilter, Logger, global};
use std::{io, process::Command, sync::Barrier, thread};

#[test]
fn init_is_explicit_and_races_are_reported() {
    assert!(global().is_none());
    assert!(!rustlog::enabled(Level::Error, "uninitialized"));
    fn unexpected() -> u32 {
        panic!("uninitialized logger evaluated a message")
    }
    rustlog::error!(field = unexpected(), "{}", unexpected());
    let path = std::env::temp_dir()
        .join(format!("rustlog-missing-parent-{}", std::process::id()))
        .join("file");
    assert!(matches!(
        Logger::builder().file(path).try_init(),
        Err(InitError::Build(_))
    ));
    assert!(global().is_none());
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    Logger::builder().writer(io::sink()).try_init()
                })
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(InitError::AlreadyInitialized)))
                .count(),
            1
        );
    });
    global().unwrap().set_filter(LevelFilter::Off);
    assert!(!rustlog::enabled(Level::Error, "global"));
    assert!(matches!(
        Logger::builder().try_init(),
        Err(InitError::AlreadyInitialized)
    ));
}

#[test]
fn env_in_child() {
    let Some(mode) = std::env::var_os("RUSTLOG_ENV_TEST") else {
        return;
    };
    assert!(global().is_none());
    if mode == "nonunicode" {
        assert!(matches!(
            rustlog::init(),
            Err(InitError::Config(rustlog::ConfigError::NonUnicode))
        ));
        assert!(global().is_none());
    } else if mode == "invalid" {
        assert!(matches!(rustlog::init(), Err(InitError::Config(_))));
        assert!(global().is_none());
    } else if mode == "absent" {
        rustlog::init().unwrap();
        assert!(rustlog::enabled(Level::Info, "worker"));
        assert!(!rustlog::enabled(Level::Debug, "worker"));
    } else {
        rustlog::init().unwrap();
        assert!(rustlog::enabled(Level::Trace, "worker::api"));
        assert!(!rustlog::enabled(Level::Info, "other"));
        for builder in [
            Logger::builder()
                .level(LevelFilter::Off)
                .from_env()
                .unwrap(),
            Logger::builder()
                .from_env()
                .unwrap()
                .level(LevelFilter::Off),
        ] {
            assert!(!builder.build().unwrap().enabled(Level::Error, "worker"));
        }
    }
}

#[test]
fn env_configuration_in_isolated_processes() {
    for (mode, value) in [
        ("valid", Some("warn,worker=trace")),
        ("invalid", Some("worker=invalid")),
        ("absent", None),
    ] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "env_in_child"])
            .env("RUSTLOG_ENV_TEST", mode);
        if let Some(value) = value {
            command.env("RUST_LOG", value);
        } else {
            command.env_remove("RUST_LOG");
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
}

#[cfg(unix)]
#[test]
fn rejects_non_unicode_rust_log() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "env_in_child"])
        .env("RUSTLOG_ENV_TEST", "nonunicode")
        .env("RUST_LOG", OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}
