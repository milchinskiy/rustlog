#![cfg(any(
    feature = "json",
    feature = "systemd",
    feature = "localtime",
    feature = "rolling"
))]

#[cfg(any(feature = "systemd", feature = "rolling"))]
use rustlog::LevelFilter;
use rustlog::{Destination, Logger};
#[cfg(any(feature = "json", feature = "systemd", feature = "rolling"))]
use rustlog::{Level, Metadata};

#[cfg(any(feature = "json", feature = "systemd", feature = "localtime"))]
mod support;
#[cfg(any(feature = "json", feature = "systemd", feature = "localtime"))]
use support::Buffer;

#[cfg(feature = "json")]
#[test]
fn json_is_single_line_with_round_trip_strings_and_typed_fields() {
    use rustlog::{ColorMode, Field, JsonFormatter, Timestamp, Value};
    use serde_json::{Value as Json, json};
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(
            Destination::writer(out.clone())
                .color(ColorMode::Always)
                .formatter(JsonFormatter::default().timestamp(Timestamp::Off)),
        )
        .build()
        .unwrap();
    let message = "東京\u{0}\n\t\u{7f}\u{85}\x1b\u{2028}\"\\🙂";
    logger
        .log(
            Metadata::new(Level::Info, "service"),
            format_args!("{message}"),
            &[
                Field::new("key", -9_i128),
                Field::new("key", true),
                Field::new("key", 1.0_f64),
                Field::new("key", f64::NEG_INFINITY),
                Field::new("level", "application"),
                Field::new("max", u128::MAX),
                Field::new("null", None::<u64>),
                Field::new("min", i128::MIN),
                Field::new("single", Some(&42_u64)),
                Field::new("finite", -1.5_f64),
                Field::new("flag", true),
                Field::new("letter", '🦀'),
                Field::new("deferred", Value::display(&"quoted")),
                Field::new("k\"\n", "v\\"),
            ],
        )
        .unwrap();
    let text = out.text();
    assert_eq!(text.lines().count(), 1);
    assert!(text.ends_with('\n'));
    assert!(!text.contains('\x1b'));
    let record: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(record["level"], "INFO");
    assert_eq!(record["message"], message);
    assert_eq!(
        record["fields"],
        json!({
            "key": null,
            "level": "application",
            "max": u128::MAX,
            "min": i128::MIN,
            "null": null,
            "single": 42,
            "finite": -1.5,
            "flag": true,
            "letter": "🦀",
            "deferred": "quoted",
            "k\"\n": "v\\",
        })
    );
    assert_eq!(text.matches("\"key\":").count(), 1, "duplicate member");
    assert!(record.get("timestamp").is_none());
    assert!(record.get("spans").is_none());

    rustlog::info!(logger: logger, "");
    let text = out.text();
    let empty: Json = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(empty["message"], "");
    assert_eq!(empty["fields"], json!({}));
}

#[cfg(feature = "systemd")]
#[test]
fn systemd_decorates_every_severity_with_the_stream_priority() {
    use rustlog::{ColorMode, SystemdFormatter, TextFormatter, Timestamp};
    let out = Buffer::default();
    let logger = Logger::builder()
        .level(LevelFilter::Trace)
        .destination(
            Destination::writer(out.clone())
                .color(ColorMode::Always)
                .formatter(SystemdFormatter::new(
                    TextFormatter::default().timestamp(Timestamp::Off),
                )),
        )
        .build()
        .unwrap();
    let levels = [
        (Level::Error, "<3>"),
        (Level::Warn, "<4>"),
        (Level::Info, "<6>"),
        (Level::Debug, "<7>"),
        (Level::Trace, "<7>"),
    ];
    for (level, _) in levels {
        logger
            .log(
                Metadata::new(level, "service"),
                format_args!("first\nsecond"),
                &[],
            )
            .unwrap();
    }
    assert_eq!(
        out.text(),
        levels
            .iter()
            .map(|(level, priority)| format!("{priority}{level} [service] first\\nsecond\n"))
            .collect::<String>()
    );
}

#[cfg(feature = "localtime")]
#[test]
fn local_time_always_has_an_explicit_offset() {
    use rustlog::{TextFormatter, Timestamp};
    let out = Buffer::default();
    let logger = Logger::builder()
        .destination(
            Destination::writer(out.clone())
                .formatter(TextFormatter::default().timestamp(Timestamp::Local)),
        )
        .build()
        .unwrap();
    rustlog::info!(logger: logger, "local");
    let output = out.text();
    let timestamp = output.split_whitespace().next().unwrap().as_bytes();
    assert_eq!(timestamp.len(), 29);
    assert!(matches!(timestamp[23], b'+' | b'-'));
    assert_eq!(timestamp[26], b':');
}

#[cfg(feature = "rolling")]
#[test]
fn rotation_retains_owned_files_and_retries_create_failures() {
    use rustlog::{RollingFile, TextFormatter, Timestamp};
    use std::{
        fs,
        num::{NonZeroU64, NonZeroUsize},
    };
    let dir = std::env::temp_dir().join(format!("rustlog-roll-{}", std::process::id()));
    let configure = || {
        let rolling = RollingFile::new(
            &dir,
            NonZeroU64::new(6).unwrap(),
            NonZeroUsize::new(2).unwrap(),
        );
        Logger::builder().level(LevelFilter::Trace).destination(
            Destination::rolling(rolling).formatter(
                TextFormatter::default()
                    .timestamp(Timestamp::Off)
                    .level(false)
                    .target(false),
            ),
        )
    };
    let logger = configure().build().unwrap();
    let emit = |message: &str| {
        logger.log(
            Metadata::new(Level::Info, "test"),
            format_args!("{message}"),
            &[],
        )
    };
    fs::write(dir.join("unrelated.log"), "keep me").unwrap();
    emit("12").unwrap();
    emit("34").unwrap();
    let collided = dir.join("rustlog-00000000000000000001.log");
    fs::write(&collided, "preexisting").unwrap();
    assert!(emit("567890123").is_err());
    assert_eq!(fs::read_to_string(&collided).unwrap(), "preexisting");
    fs::remove_file(&collided).unwrap();
    emit("567890123").unwrap();
    emit("z").unwrap();
    logger.flush().unwrap();
    drop(logger);
    assert!(!dir.join("rustlog-00000000000000000000.log").exists());
    assert_eq!(fs::read_to_string(&collided).unwrap(), "567890123\n");
    assert_eq!(
        fs::read_to_string(dir.join("rustlog-00000000000000000002.log")).unwrap(),
        "z\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("unrelated.log")).unwrap(),
        "keep me"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "rolling")]
fn rolling_logger(
    dir: &std::path::Path,
    max: u64,
    retain: usize,
) -> Result<Logger, rustlog::OutputError> {
    use rustlog::{RollingFile, TextFormatter, Timestamp};
    Logger::builder()
        .destination(
            Destination::rolling(
                RollingFile::new(dir, max.try_into().unwrap(), retain.try_into().unwrap())
                    .prefix("service")
                    .unwrap(),
            )
            .formatter(
                TextFormatter::default()
                    .timestamp(Timestamp::Off)
                    .level(false)
                    .target(false),
            ),
        )
        .build()
}

#[cfg(feature = "rolling")]
#[test]
fn rolling_resumes_existing_size_and_prunes_across_restarts() {
    use std::fs;
    let base = std::env::temp_dir().join(format!("rustlog-resume-{}", std::process::id()));
    let dir = base.join("logs");
    let active = dir.join("service-00000000000000000000.log");
    let second = dir.join("service-00000000000000000001.log");
    let third = dir.join("service-00000000000000000002.log");

    {
        let logger = rolling_logger(&dir, 6, 3).unwrap();
        rustlog::info!(logger: logger, "ab");
        logger.flush().unwrap();
    }
    assert_eq!(fs::read_to_string(&active).unwrap(), "ab\n");
    fs::write(dir.join("other-00000000000000000000.log"), "other").unwrap();
    fs::write(dir.join("service-1.log"), "unmanaged").unwrap();
    {
        let logger = rolling_logger(&dir, 6, 3).unwrap();
        rustlog::info!(logger: logger, "cd");
        rustlog::info!(logger: logger, "efg");
        assert_eq!(fs::read_to_string(&active).unwrap(), "ab\ncd\n");
        assert_eq!(fs::read_to_string(&second).unwrap(), "efg\n");
    }

    // Simulate an application stopped midway through a write.
    fs::write(&second, "incomplete").unwrap();
    let logger = rolling_logger(&dir, 100, 2).unwrap();
    rustlog::info!(logger: logger, "new");
    logger.flush().unwrap();
    assert!(!active.exists());
    assert_eq!(fs::read_to_string(second).unwrap(), "incomplete");
    assert_eq!(fs::read_to_string(third).unwrap(), "new\n");
    assert_eq!(
        fs::read_to_string(dir.join("other-00000000000000000000.log")).unwrap(),
        "other"
    );
    assert_eq!(
        fs::read_to_string(dir.join("service-1.log")).unwrap(),
        "unmanaged"
    );
    drop(logger);
    // Pruning also runs at startup, even with no further writes.
    drop(rolling_logger(&dir, 100, 1).unwrap());
    assert!(!dir.join("service-00000000000000000001.log").exists());
    fs::remove_dir_all(base).unwrap();
}

#[cfg(feature = "rolling")]
#[test]
fn rolling_retries_retention_after_an_unexpected_entry_and_detects_exhaustion() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("rustlog-prune-{}", std::process::id()));
    let first = dir.join("service-00000000000000000000.log");
    let second = dir.join("service-00000000000000000001.log");
    let third = dir.join("service-00000000000000000002.log");
    let logger = rolling_logger(&dir, 2, 2).unwrap();
    let emit = |text: &str| {
        logger.log(
            Metadata::new(Level::Info, "rolling"),
            format_args!("{text}"),
            &[],
        )
    };
    emit("a").unwrap();
    emit("b").unwrap();
    fs::remove_file(&first).unwrap();
    fs::create_dir(&first).unwrap();
    assert!(emit("c").is_err());
    assert!(first.is_dir());
    assert_eq!(fs::read_to_string(&third).unwrap(), "");
    fs::remove_dir(&first).unwrap();
    emit("c").unwrap();
    assert_eq!(fs::read_to_string(&second).unwrap(), "b\n");
    assert_eq!(fs::read_to_string(&third).unwrap(), "c\n");
    drop(logger);

    let highest = dir.join(format!("service-{:020}.log", u64::MAX));
    fs::write(&highest, "full\n").unwrap();
    let logger = rolling_logger(&dir, 2, 2).unwrap();
    let error = logger
        .log(
            Metadata::new(Level::Info, "rolling"),
            format_args!("next"),
            &[],
        )
        .unwrap_err();
    assert!(error.to_string().contains("sequence exhausted"));
    assert_eq!(fs::read_to_string(highest).unwrap(), "full\n");
    drop(logger);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(all(feature = "rolling", unix))]
#[test]
fn rolling_does_not_follow_or_remove_managed_looking_symlinks() {
    use std::{fs, os::unix::fs::symlink};
    let dir = std::env::temp_dir().join(format!("rustlog-links-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("unrelated"), "untouched").unwrap();
    let path = dir.join("service-00000000000000000001.log");
    symlink("unrelated", &path).unwrap();
    let logger = rolling_logger(&dir, 2, 1).unwrap();
    rustlog::info!(logger: logger, "a");
    assert!(
        logger
            .log(
                Metadata::new(Level::Info, "rolling"),
                format_args!("b"),
                &[]
            )
            .is_err()
    );
    assert!(fs::symlink_metadata(path).unwrap().is_symlink());
    assert_eq!(
        fs::read_to_string(dir.join("unrelated")).unwrap(),
        "untouched"
    );
    drop(logger);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "rolling")]
#[test]
fn rolling_resolves_relative_paths_at_build_time() {
    use std::{fs, path::Path, process::Command};
    const CHILD: &str = "RUSTLOG_ROLLING_CWD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let filename = "service-00000000000000000000.log";
        let other = Path::new("other");
        let logger = rolling_logger(Path::new("logs"), 2, 1).unwrap();
        let emit = |text: &str| {
            logger.log(
                Metadata::new(Level::Info, "rolling"),
                format_args!("{text}"),
                &[],
            )
        };
        emit("a").unwrap();
        fs::create_dir_all(other.join("logs")).unwrap();
        fs::write(other.join("logs").join(filename), "unrelated").unwrap();
        std::env::set_current_dir(other).unwrap();
        emit("b").unwrap();
        logger.flush().unwrap();
        assert_eq!(
            fs::read_to_string(Path::new("logs").join(filename)).unwrap(),
            "unrelated"
        );
        assert!(!Path::new("../logs").join(filename).exists());
        assert_eq!(
            fs::read_to_string("../logs/service-00000000000000000001.log").unwrap(),
            "b\n"
        );
        return;
    }

    let dir = std::env::temp_dir().join(format!("rustlog-cwd-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "rolling_resolves_relative_paths_at_build_time"])
        .env(CHILD, "1")
        .current_dir(&dir)
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
}
