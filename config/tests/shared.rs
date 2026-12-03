// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: MIT

//! The settings cases shared with `Reika.Config` (C#), from
//! `reika-epoch/tests/config` (its README has the format). CI checks
//! reika-epoch out as `.reika-epoch`; locally it is the checkout beside
//! this one, or `REIKA_EPOCH`.

use std::path::{Path, PathBuf};

use reika_config::{Layers, Schema, load};
use toml::{Table, Value};

fn cases_dir() -> Option<PathBuf> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        std::env::var_os("REIKA_EPOCH").map(PathBuf::from),
        Some(crate_dir.join("../.reika-epoch")),
        Some(crate_dir.join("../../reika-epoch")),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(|root| root.join("tests/config"))
        .find(|dir| dir.is_dir())
}

fn read_table(path: &Path) -> Table {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn strings(case: &Table, key: &str) -> Vec<String> {
    case.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

/// Runs one case; returns what is wrong with it.
fn run(dir: &Path) -> Result<(), String> {
    let case = read_table(&dir.join("case.toml"));
    let defaults = std::fs::read_to_string(dir.join("defaults.toml")).map_err(|e| e.to_string())?;
    let free = strings(&case, "free-tables");
    let free: Vec<&str> = free.iter().map(String::as_str).collect();
    let schema = Schema {
        defaults: &defaults,
        version: case["version"].as_integer().unwrap(),
        free_tables: &free,
    };
    let layers = Layers {
        paths: strings(&case, "layers").iter().map(|l| dir.join(l)).collect(),
    };
    let result = load::<Table>(&schema, &layers);

    if let Some(error) = case.get("error").and_then(Value::as_table) {
        let e = match result {
            Ok(_) => return Err("loaded, but an error was expected".into()),
            Err(e) => e,
        };
        let layer = error["layer"].as_str().unwrap();
        let want_path = (layer != "defaults").then(|| dir.join(layer));
        if e.path != want_path {
            return Err(format!("error in {:?}, expected {layer}: {e}", e.path));
        }
        if let Some(line) = error.get("line").and_then(Value::as_integer)
            && e.position.map(|p| p.0 as i64) != Some(line)
        {
            return Err(format!("error at {:?}, expected line {line}: {e}", e.position));
        }
        return Ok(());
    }

    let loaded = result.map_err(|e| format!("failed: {e}"))?;
    let expected = read_table(&dir.join(case["expected"].as_str().unwrap()));
    if loaded.value != expected {
        return Err(format!(
            "merged settings differ\n--- got\n{}\n--- expected\n{}",
            toml::to_string(&loaded.value).unwrap(),
            toml::to_string(&expected).unwrap()
        ));
    }

    let mut want: Vec<String> = Vec::new();
    for w in case
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let path = dir.join(w["layer"].as_str().unwrap());
        want.push(match w["kind"].as_str().unwrap() {
            "unknown-key" => format!(
                "{}: unknown setting `{}`",
                path.display(),
                w["key"].as_str().unwrap()
            ),
            "old-version" => format!(
                "{}: written for settings version {}",
                path.display(),
                w["version"].as_integer().unwrap()
            ),
            other => return Err(format!("unknown warning kind {other}")),
        });
    }
    let got = &loaded.warnings;
    let missing: Vec<&String> = want
        .iter()
        .filter(|w| !got.iter().any(|g| g.starts_with(w.as_str())))
        .collect();
    if !missing.is_empty() || got.len() != want.len() {
        return Err(format!("warnings {got:?}, expected {want:?}"));
    }
    Ok(())
}

#[test]
fn shared_cases() {
    let Some(dir) = cases_dir() else {
        assert!(
            std::env::var_os("CI").is_none(),
            "reika-epoch/tests/config not found; CI must check reika-epoch out as .reika-epoch"
        );
        eprintln!("skipped: no reika-epoch checkout (set REIKA_EPOCH)");
        return;
    };
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("case.toml").is_file())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no cases in {}", dir.display());
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|c| {
            run(c)
                .err()
                .map(|e| format!("{}: {e}", c.file_name().unwrap().to_string_lossy()))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {} cases failed:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}
