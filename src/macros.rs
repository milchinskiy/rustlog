/// Writes a record at a dynamic severity through a local or global logger.
///
/// Syntax is `log!(level, [logger: handle,] [target: "target",]
/// [key = value, …] "format string", arguments…)`. The default target is the
/// calling module path. A logger expression is borrowed. Global calls before
/// installation skip input evaluation. Fields and message arguments are
/// evaluated only for admitted records. Fields are converted with
/// [`Into<Value>`](crate::Value).
///
/// The admission retains its filter snapshot through delivery, even if input
/// evaluation changes the filters. Evaluating arguments follows ordinary Rust
/// panic behavior and can suspend without guarding the thread against
/// unrelated logging.
///
/// The macro is best-effort. Check [`Logger::stats`](crate::Logger::stats) or
/// use [`Logger::log`](crate::Logger::log) for errors.
#[macro_export]
macro_rules! log {
    ($level:expr, logger: $logger:expr, $($args:tt)+) => {
        $crate::__log_target!($level, ($logger), $($args)+)
    };
    ($level:expr, $($args:tt)+) => {
        $crate::__log_target!($level, (), $($args)+)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_target {
    ($level:expr, $logger:tt, target: $target:expr, $($args:tt)+) => {
        $crate::__log_fields!($level, $logger, ($target), (), $($args)+)
    };
    ($level:expr, $logger:tt, $($args:tt)+) => {
        $crate::__log_fields!($level, $logger, (), (), $($args)+)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_fields {
    ($level:expr, $logger:tt, $target:tt, ($($fields:expr,)*), $key:ident = $value:expr, $($args:tt)+) => {
        $crate::__log_fields!(
            $level, $logger, $target,
            ($($fields,)* $crate::Field::new(::core::stringify!($key), $value),),
            $($args)+
        )
    };
    ($level:expr, ($($logger:expr)?), ($($target:expr)?), ($($fields:expr,)*), $($args:tt)+) => {{
        if let ::core::option::Option::Some(__logger) = $crate::__select_logger!($($logger)?) {
            let __target = &$crate::__select_target!($($target)?);
            let __metadata = $crate::__metadata!($level, ::core::convert::AsRef::<str>::as_ref(__target));
            if let ::core::option::Option::Some(__admission) = __logger.__prepare(__metadata) {
                let _ = __admission.submit(::core::format_args!($($args)+), &[$($fields),*]);
            }
        }
    }};
}

/// Writes a TRACE record. Accepts the options and fields of [`log!`](crate::log).
#[macro_export]
macro_rules! trace {
    ($($args:tt)+) => { $crate::log!($crate::Level::Trace, $($args)+) };
}

/// Writes a DEBUG record. Accepts the options and fields of [`log!`](crate::log).
#[macro_export]
macro_rules! debug {
    ($($args:tt)+) => { $crate::log!($crate::Level::Debug, $($args)+) };
}

/// Writes an INFO record. Accepts the options and fields of [`log!`](crate::log).
#[macro_export]
macro_rules! info {
    ($($args:tt)+) => { $crate::log!($crate::Level::Info, $($args)+) };
}

/// Writes a WARN record. Accepts the options and fields of [`log!`](crate::log).
#[macro_export]
macro_rules! warn {
    ($($args:tt)+) => { $crate::log!($crate::Level::Warn, $($args)+) };
}

/// Writes an ERROR record. Accepts the options and fields of [`log!`](crate::log).
#[macro_export]
macro_rules! error {
    ($($args:tt)+) => { $crate::log!($crate::Level::Error, $($args)+) };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __select_logger {
    () => {
        $crate::global()
    };
    ($logger:expr) => {
        ::core::option::Option::Some::<&$crate::Logger>(&$logger)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __select_target {
    () => {
        ::core::module_path!()
    };
    ($target:expr) => {
        $target
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __metadata {
    ($level:expr, $target:expr) => {
        $crate::Metadata::new($level, $target).with_source(
            ::core::option::Option::Some(::core::module_path!()),
            ::core::option::Option::Some(::core::file!()),
            ::core::option::Option::Some(::core::line!()),
        )
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __timer_level {
    () => {
        $crate::Level::Info
    };
    ($level:expr) => {
        $level
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __start_timer {
    (($($logger:expr)?), ($($level:expr)?), ($($target:expr)?), $label:expr) => {
        let _rustlog_logger = $crate::__select_logger!($($logger)?);
        // Keep borrowed temporaries in the caller's scope for the guard.
        let _rustlog_target = if _rustlog_logger.is_some() {
            ::core::option::Option::Some(&$crate::__select_target!($($target)?))
        } else {
            ::core::option::Option::None
        };
        let _rustlog_timer = match (_rustlog_logger, _rustlog_target) {
            (::core::option::Option::Some(logger), ::core::option::Option::Some(target)) => logger.timer(
                $crate::__metadata!($crate::__timer_level!($($level)?), ::core::convert::AsRef::<str>::as_ref(target)),
                || $label,
            ),
            _ => ::core::option::Option::None,
        };
    };
}

/// Times a lexical scope, or returns the value of a timed block.
///
/// Syntax is `scope_time!([logger: handle,] [level: Level::Info,]
/// [target: "target",] "label" [, { block }])`. The label is lazy and
/// accepts `&str` or `String`. Borrowed or owned target expressions stay alive
/// through the timer. Runs on early return and unwind, and includes
/// time spent suspended across `.await`.
#[macro_export]
macro_rules! scope_time {
    (logger: $logger:expr, $($args:tt)+) => { $crate::__timer_options!(($logger), $($args)+) };
    ($($args:tt)+) => { $crate::__timer_options!((), $($args)+) };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __timer_options {
    ($logger:tt, level: $level:expr, $($args:tt)+) => {
        $crate::__timer_options!(@target $logger, ($level), $($args)+)
    };
    ($logger:tt, $($args:tt)+) => { $crate::__timer_options!(@target $logger, (), $($args)+) };
    (@target $logger:tt, $level:tt, target: $target:expr, $($args:tt)+) => {
        $crate::__timer_options!(@body $logger, $level, ($target), $($args)+)
    };
    (@target $logger:tt, $level:tt, $($args:tt)+) => {
        $crate::__timer_options!(@body $logger, $level, (), $($args)+)
    };
    (@body $logger:tt, $level:tt, $target:tt, $label:expr, $body:block $(,)?) => {{
        $crate::__start_timer!($logger, $level, $target, $label);
        $body
    }};
    (@body $logger:tt, $level:tt, $target:tt, $label:expr $(,)?) => {
        $crate::__start_timer!($logger, $level, $target, $label);
    };
}
