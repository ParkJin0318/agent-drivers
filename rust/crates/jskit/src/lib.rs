#[cfg(all(feature = "rt", not(target_arch = "wasm32")))]
pub mod child;
pub mod console;
pub mod error;
pub mod intl;
pub mod json;
mod json_syntax;
pub mod lines;
pub mod num;
pub mod regex;
#[cfg(all(feature = "rt", not(target_arch = "wasm32")))]
pub mod rt;
pub mod text;
pub mod time;

pub use error::{Error, Result};
pub use lines::LineBuffer;
pub use num::Num;
pub use serde_json::{Map, Value, json as value};

/// A union of string literals: `string_enum! { pub enum Kind { Read = "read", Edit = "edit" } }`.
/// Gives `ALL`, `as_str`, `parse`, `Display` and serde by the literal.
#[macro_export]
macro_rules! string_enum {
    ($($(#[$meta:meta])* $vis:vis enum $name:ident { $($(#[$inner:meta])* $variant:ident = $text:literal),+ $(,)? })+) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name { $($(#[$inner])* $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }

            pub fn parse(text: &str) -> ::std::option::Option<Self> {
                match text { $($text => ::std::option::Option::Some($name::$variant),)+ _ => ::std::option::Option::None }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl $crate::serde::Serialize for $name {
            fn serialize<S: $crate::serde::Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::serde::Deserializer<'de>>(deserializer: D) -> ::std::result::Result<Self, D::Error> {
                let text = <::std::string::String as $crate::serde::Deserialize>::deserialize(deserializer)?;
                $name::parse(&text).ok_or_else(|| $crate::serde::de::Error::custom(::std::format!("unknown {}: {}", stringify!($name), text)))
            }
        }
    )+};
}

pub use serde;
