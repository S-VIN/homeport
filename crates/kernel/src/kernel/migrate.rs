//! Tables: the migration scripts of the kernel and the plugins, and reading
//! every persisted state at start.
use super::*;

/// The kernel's own scripts (crates/kernel/migrations).
const SCRIPTS: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// Run the scripts of the kernel and of `plugins` that have not run in this
/// database yet, in name order, each in its own transaction. `kernel_migrations`
/// records `<plugin>/<file>` of every script that ran.
pub(crate) fn migrate(store: &Store, plugins: &[&'static Plugin]) -> Result<()> {
    let owners = std::iter::once(("kernel", "homeport", SCRIPTS))
        .chain(plugins.iter().map(|p| (p.id, p.name, p.migrations)));
    let mut applied = Vec::new();
    for (owner, name, scripts) in owners {
        for (file, sql) in scripts {
            let id = format!("{owner}/{file}");
            let fresh = store
                .transaction(|tx| {
                    if ran(tx, &id)? {
                        return Ok(false);
                    }
                    tx.sql().execute_batch(sql)?;
                    tx.put(&crate::state::MigrationRow {
                        id: id.clone(),
                        at: crate::now() as i64,
                    })?;
                    Ok(true)
                })
                .map_err(|e| Error::msg(format!("{name}: migration {file} failed: {e}")))?;
            if fresh && !applied.contains(&name) {
                applied.push(name);
            }
        }
    }
    if !applied.is_empty() {
        log::info!("Database tables updated for {}", applied.join(", "));
    }
    Ok(())
}

/// The script ran here (before the kernel's first one there is no journal).
fn ran(tx: &crate::store::Tx<'_>, id: &str) -> Result<bool> {
    Ok(journal(tx)? && tx.get::<crate::state::MigrationRow>(id)?.is_some())
}
fn journal(tx: &crate::store::Tx<'_>) -> Result<bool> {
    Ok(tx.sql().query_row(
        "SELECT count(*) > 0 FROM sqlite_schema WHERE type = 'table' AND name = 'kernel_migrations'",
        [],
        |r| r.get(0),
    )?)
}

/// The error code of a database a newer Homeport changed.
pub(crate) const NEWER: &str = "newer";

/// The version of Homeport that last opened the database, in `kernel_settings`.
const VERSION: &str = "kernel.version";

/// Refuse a database that a newer Homeport has changed: its journal has a
/// script of the kernel or of a plugin in `catalog` that this build lacks.
/// Scripts of plugins this build does not know are left alone.
pub(crate) fn check_version(store: &Store, catalog: &[&'static Plugin]) -> Result<()> {
    let owners: Vec<_> = std::iter::once(("kernel", SCRIPTS))
        .chain(catalog.iter().map(|p| (p.id, p.migrations)))
        .collect();
    let newer = store.transaction(|tx| {
        if !journal(tx)? {
            return Ok(None);
        }
        let unknown = tx
            .all::<crate::state::MigrationRow>()?
            .into_iter()
            .any(|r| {
                owners.iter().any(|(owner, scripts)| {
                    r.id.strip_prefix(owner)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|file| !scripts.iter().any(|(f, _)| *f == file))
                })
            });
        if !unknown {
            return Ok(None);
        }
        let saved = tx.get::<SettingRow>(VERSION)?;
        Ok(Some(
            saved
                .and_then(|row| serde_json::from_str::<String>(&row.json).ok())
                .unwrap_or_default(),
        ))
    })?;
    match newer {
        None => Ok(()),
        Some(version) => {
            // The version only when it is newer: an equal one (a development
            // build) would read as nonsense.
            let by = match crate::updates::newer(&version, crate::updates::VERSION) {
                true => format!("Homeport {version}"),
                false => "a newer Homeport".to_owned(),
            };
            Err(Error::new(
                NEWER,
                format!("These settings were saved by {by}. Update Homeport to use them."),
            ))
        }
    }
}

/// Note this build's version as the last one that opened the database.
pub(crate) fn record_version(store: &Store) -> Result<()> {
    let json =
        serde_json::to_string(crate::updates::VERSION).map_err(|e| Error::msg(e.to_string()))?;
    store.transaction(|tx| {
        if tx
            .get::<SettingRow>(VERSION)?
            .is_none_or(|row| row.json != json)
        {
            tx.put(&SettingRow {
                id: VERSION.into(),
                json: json.clone(),
            })?;
        }
        Ok(())
    })
}

/// Read every persisted state. A setting that no longer reads (an older or
/// damaged value) starts from its default instead of stopping the app, with a
/// warning; import validation (`strict`) refuses it.
pub(super) fn load_cells(
    store: &Store,
    reg: &mut Registry,
    strict: bool,
) -> Result<HashMap<&'static str, Cell>> {
    let mut warnings = Vec::new();
    let cells = store.transaction(|tx| {
        let mut cells = HashMap::new();
        for (name, plugin, p) in &reg.persist {
            let value = match ((p.load)(tx), &p.fallback) {
                (Ok(value), _) => value,
                (Err(e), Some(default)) if !strict && e.code == "setting" => {
                    set_aside(tx, name)?;
                    let owner = plugin.map_or("homeport", |i| reg.plugins[i].name);
                    let warning = format!("{owner}: the saved setting {name} could not be read, so its default is used.");
                    warnings.push(("Settings", warning));
                    default()
                }
                (Err(e), _) => return Err(e),
            };
            cells.insert(*name, Cell { value });
        }
        Ok(cells)
    })?;
    reg.warnings.extend(warnings);
    Ok(cells)
}

/// Keep an unreadable setting as `<name>.broken` and drop it, so the profile
/// still exports and imports cleanly.
fn set_aside(tx: &crate::store::Tx<'_>, name: &str) -> Result<()> {
    if let Some(row) = tx.get::<SettingRow>(name)? {
        tx.put(&SettingRow {
            id: format!("{name}.broken"),
            json: row.json,
        })?;
        tx.delete::<SettingRow>(name)?;
    }
    Ok(())
}
