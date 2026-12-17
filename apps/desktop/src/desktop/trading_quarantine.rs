use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use aeris_platform_runtime::fs::move_to_vacant_path;
use aeris_release_lifecycle::pending_trading_quarantine;

/// Resolve an interrupted quarantine before SQLite can recreate the primary or its sidecars.
pub(super) fn recover(database: &Path) -> io::Result<()> {
    restore_pending(
        database,
        &pending_trading_quarantine(database),
        move_to_vacant_path,
    )
}

pub(super) fn is_pending(database: &Path) -> io::Result<bool> {
    Ok(path_type(&pending_trading_quarantine(database))?.is_some())
}

pub(super) fn quarantine(database: &Path) -> io::Result<PathBuf> {
    quarantine_with_move(database, move_to_vacant_path)
}

pub(super) fn quarantine_with_move(
    database: &Path,
    mut move_path: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let names = database_names(database)?;
    let pending = pending_trading_quarantine(database);
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let archive = database.with_file_name(format!("trading.corrupt-{unix}"));

    // Move the primary first, restore it last. An interrupted operation must not leave
    // a primary visible as healthy while the committed WAL is somewhere else.
    require_database_file(database)?;
    fs::create_dir(&pending)?;
    if let Err(error) = move_into_archive(database, &pending, &archive, &names, &mut move_path) {
        restore_pending(database, &pending, &mut move_path).map_err(|restore_error| {
            io::Error::other(format!(
                "quarantine failed: {error}; restore from {} failed: {restore_error}",
                pending.display()
            ))
        })?;
        return Err(error);
    }
    Ok(archive.join(&names[0]))
}

fn move_into_archive(
    database: &Path,
    pending: &Path,
    archive: &Path,
    names: &[OsString; 3],
    move_path: &mut impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    for (index, name) in names.iter().enumerate() {
        let source = database.with_file_name(name);
        match path_type(&source)? {
            Some(kind) if kind.is_file() => move_path(&source, &pending.join(name))?,
            None if index != 0 => {}
            _ => {
                return Err(io::Error::other(format!(
                    "{} is not a regular file",
                    source.display()
                )));
            }
        }
    }
    // The only commit point publishes the complete group under one archive name.
    if let Err(error) = move_path(pending, archive) {
        // A sync error can come back after rename. In that case the archive already
        // contains the complete group; after a crash either namespace is recoverable.
        if path_type(pending)?.is_none() && path_type(archive)?.is_some_and(|kind| kind.is_dir()) {
            aeris_observability::diagnostic!("trading quarantine commit sync failed: {error}");
        } else {
            return Err(error);
        }
    }
    Ok(())
}

fn restore_pending(
    database: &Path,
    pending: &Path,
    mut move_path: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match path_type(pending)? {
        None => return Ok(()),
        Some(kind) if kind.is_dir() => {}
        _ => {
            return Err(io::Error::other(
                "quarantine staging path is not a plain directory",
            ));
        }
    }
    let names = database_names(database)?;
    let mut moves = Vec::new();
    for entry in fs::read_dir(pending)? {
        let entry = entry?;
        let name = entry.file_name();
        let destination = database.with_file_name(&name);
        if !entry.file_type()?.is_file()
            || !names.contains(&name)
            || path_type(&destination)?.is_some()
        {
            return Err(io::Error::other(format!(
                "unsafe quarantine restore for {}",
                entry.path().display()
            )));
        }
        moves.push((entry.path(), destination));
    }
    if !moves.iter().any(|(_, destination)| destination == database) {
        // With the primary already live, no moved sidecars should remain. Don’t
        // merge an archive into a file recreated by something outside Aeris.
        require_database_file(database)?;
        if !moves.is_empty() {
            return Err(io::Error::other(
                "quarantine staging is missing the primary database",
            ));
        }
    }
    moves.sort_unstable_by_key(|(_, destination)| destination == database);
    for (source, destination) in moves {
        move_path(&source, &destination)?;
    }
    fs::remove_dir(pending)
}

fn database_names(database: &Path) -> io::Result<[OsString; 3]> {
    let name = database
        .file_name()
        .ok_or_else(|| io::Error::other("database path has no file name"))?;
    Ok(["", "-wal", "-shm"].map(|suffix| {
        let mut name = name.to_owned();
        name.push(suffix);
        name
    }))
}

fn require_database_file(database: &Path) -> io::Result<()> {
    if path_type(database)?.is_some_and(|kind| kind.is_file()) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} is not a regular file",
            database.display()
        )))
    }
}

fn path_type(path: &Path) -> io::Result<Option<fs::FileType>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
