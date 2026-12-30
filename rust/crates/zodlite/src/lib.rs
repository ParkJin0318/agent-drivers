mod issue;
mod json_schema;
mod parse;
mod schema;

pub use issue::{Issue, IssueCode, PathPart, SchemaError};
pub use schema::{
    Schema, Shape, any, array, boolean, discriminated, enumeration, lazy, literal, null, number, object, preprocess, record, record_of, string, union, unknown,
};

#[macro_export]
macro_rules! shape {
    ($($key:literal : $schema:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut shape = $crate::Shape::new();
        $(shape.insert($key.to_owned(), $schema);)*
        shape
    }};
}
