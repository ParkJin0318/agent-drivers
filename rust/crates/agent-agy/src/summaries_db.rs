use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use agent_core::uri::encode_uri;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

fn readable(path: &str, flags: OpenFlags) -> Option<Connection> {
    let open = || -> rusqlite::Result<Connection> {
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(Duration::ZERO)?;
        db.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(db)
    };
    open().ok()
}

fn creates_wal(path: &str) -> bool {
    const READ_VERSION: usize = 19;
    const WAL: u8 = 2;
    let mut header = [0; READ_VERSION + 1];
    let in_wal_mode = File::open(path).and_then(|mut file| file.read_exact(&mut header)).is_ok() && header[READ_VERSION] == WAL;
    in_wal_mode && fs::canonicalize(path).is_ok_and(|real| !Path::new(&format!("{}-wal", real.display())).exists())
}

pub fn open_agy_database(path: &str) -> Option<Connection> {
    if !Path::new(path).exists() {
        return None;
    }
    let plain = if creates_wal(path) { None } else { readable(path, OpenFlags::empty()) };
    plain.or_else(|| readable(&format!("file:{}?immutable=1", encode_uri(path)), OpenFlags::SQLITE_OPEN_URI))
}

pub use open_agy_database as open_agy_summaries;

pub(crate) fn column_text(value: ValueRef<'_>) -> Option<String> {
    match value {
        ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
        _ => None,
    }
}
