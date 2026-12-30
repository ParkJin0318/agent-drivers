use std::fmt::Arguments;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub fn log(text: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| println!("{text}")));
}

pub fn error(text: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| eprintln!("{text}")));
}

#[macro_export]
macro_rules! console_log {
    ($($text:tt)*) => { $crate::console::log(::std::format_args!($($text)*)) };
}

#[macro_export]
macro_rules! console_error {
    ($($text:tt)*) => { $crate::console::error(::std::format_args!($($text)*)) };
}
