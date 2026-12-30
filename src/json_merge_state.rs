//! Per-overlay ownership data for reversible JSON merges.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::json_merge::deep_merge;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct MergeState {
    paths: BTreeMap<String, MergePath>,
    #[serde(default)]
    containers: BTreeMap<String, ContainerState>,
}

#[derive(Debug, Deserialize, Serialize)]
struct ContainerState {
    before: Option<String>,
    applied: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct MergePath {
    before: Option<String>,
    applied: String,
}

impl MergeState {
    pub(crate) fn capture(before: &Value, overlay: &Value) -> Result<Self> {
        let merged = deep_merge(before, overlay).merged;
        let mut paths = BTreeMap::new();
        collect_paths(Some(before), overlay, "", &mut paths, &merged);

        let mut containers = BTreeMap::new();
        for pointer in paths.keys() {
            let mut parent = parent_pointer(pointer);
            while let Some(path) = parent {
                let prior = before.pointer(path).map(encode_value).transpose()?;
                let applied = merged
                    .pointer(path)
                    .map(encode_value)
                    .transpose()?
                    .unwrap_or_default();
                containers
                    .entry(path.to_string())
                    .or_insert(ContainerState {
                        before: prior,
                        applied,
                    });
                parent = parent_pointer(path);
            }
        }

        Ok(Self { paths, containers })
    }

    pub(crate) fn serialize(&self) -> Result<String> {
        serde_json::to_string(self).context("Failed to serialize JSON merge ownership state")
    }

    pub(crate) fn parse(data: &str) -> Result<Self> {
        serde_json::from_str(data).context("Failed to parse JSON merge ownership state")
    }

    pub(crate) fn path_entries(&self) -> impl Iterator<Item = (&str, Option<&str>, &str)> {
        self.paths.iter().map(|(path, entry)| {
            (
                path.as_str(),
                entry.before.as_deref(),
                entry.applied.as_str(),
            )
        })
    }

    pub(crate) fn containers(&self) -> impl Iterator<Item = (&str, Option<&str>, &str)> {
        self.containers.iter().map(|(path, state)| {
            (
                path.as_str(),
                state.before.as_deref(),
                state.applied.as_str(),
            )
        })
    }

    pub(crate) fn has_container(&self, path: &str) -> bool {
        self.containers.contains_key(path)
    }

    pub(crate) fn has_path(&self, path: &str) -> bool {
        self.paths.contains_key(path)
    }

    pub(crate) fn rebase_before_if(
        &mut self,
        path: &str,
        expected: &str,
        before: Option<&str>,
    ) -> bool {
        if let Some(entry) = self.paths.get_mut(path) {
            if entry.before.as_deref() == Some(expected) {
                entry.before = before.map(str::to_string);
                return true;
            }
        } else if let Some(entry) = self.containers.get_mut(path)
            && entry.before.as_deref() == Some(expected)
        {
            entry.before = before.map(str::to_string);
            return true;
        }
        false
    }

    pub(crate) fn rebase_descendant_before(
        &mut self,
        parent: &str,
        child: &str,
        expected: &str,
        before: Option<&str>,
    ) -> Result<bool> {
        let Some(parent_entry) = self.paths.get_mut(parent) else {
            return Ok(false);
        };
        let mut parent_value = parent_entry
            .before
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()?
            .unwrap_or_else(|| Value::Object(Map::new()));
        if parent_value
            .pointer(&child[parent.len()..])
            .is_none_or(|value| serde_json::to_string(value).is_ok_and(|value| value != expected))
        {
            return Ok(false);
        }
        set_pointer(&mut parent_value, &child[parent.len()..], before)?;
        parent_entry.before = Some(serde_json::to_string(&parent_value)?);
        Ok(true)
    }
}

fn collect_paths(
    before: Option<&Value>,
    overlay: &Value,
    pointer: &str,
    paths: &mut BTreeMap<String, MergePath>,
    merged: &Value,
) {
    if let Value::Object(overlay_object) = overlay {
        let before_object = before.and_then(Value::as_object);
        if overlay_object.is_empty() && before_object.is_none() {
            insert_path(paths, pointer, before, merged);
            return;
        }
        for (key, overlay_value) in overlay_object {
            let escaped = key.replace('~', "~0").replace('/', "~1");
            let child_pointer = format!("{pointer}/{escaped}");
            let before_value = before_object.and_then(|object| object.get(key));
            collect_paths(before_value, overlay_value, &child_pointer, paths, merged);
        }
    } else {
        insert_path(paths, pointer, before, merged);
    }
}

fn insert_path(
    paths: &mut BTreeMap<String, MergePath>,
    pointer: &str,
    before: Option<&Value>,
    merged: &Value,
) {
    let applied = merged.pointer(pointer).unwrap_or(merged);
    paths.insert(
        pointer.to_string(),
        MergePath {
            before: before
                .map(encode_value)
                .transpose()
                .expect("JSON serialization is infallible"),
            applied: serde_json::to_string(applied).expect("JSON serialization is infallible"),
        },
    );
}

fn encode_value(value: &Value) -> Result<String> {
    serde_json::to_string(value).context("Failed to serialize JSON merge value")
}

fn parent_pointer(pointer: &str) -> Option<&str> {
    if pointer.is_empty() {
        None
    } else {
        pointer.rsplit_once('/').map(|(parent, _)| parent)
    }
}

pub(crate) fn set_pointer(root: &mut Value, pointer: &str, value: Option<&str>) -> Result<()> {
    if pointer.is_empty() {
        if let Some(value) = value {
            *root = serde_json::from_str(value)?;
        }
        return Ok(());
    }
    let tokens: Vec<String> = pointer
        .strip_prefix('/')
        .context("Invalid JSON pointer")?
        .split('/')
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect();
    let (last, parents) = tokens.split_last().context("Invalid JSON pointer")?;
    let mut current = root;
    for token in parents {
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        current = current
            .as_object_mut()
            .expect("object created above")
            .entry(token.clone())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if !current.is_object() {
        *current = Value::Object(Map::new());
    }
    let object = current.as_object_mut().expect("object created above");
    if let Some(value) = value {
        object.insert(last.clone(), serde_json::from_str(value)?);
    } else {
        object.remove(last);
    }
    Ok(())
}

pub(crate) fn remove_empty_containers(
    root: &mut Value,
    state: &MergeState,
    restored_paths: &[String],
) -> Result<()> {
    let mut containers: Vec<_> = state
        .containers()
        .filter(|(container, _, _)| {
            restored_paths
                .iter()
                .any(|path| path.starts_with(&format!("{container}/")))
        })
        .collect();
    containers.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.matches('/').count()));
    for (path, before, _) in containers {
        if before
            .and_then(|value| serde_json::from_str::<Value>(value).ok())
            .is_none_or(|value| !value.is_object())
            && root.pointer(path).is_some_and(Value::is_object)
            && root
                .pointer(path)
                .and_then(Value::as_object)
                .is_some_and(Map::is_empty)
        {
            set_pointer(root, path, before)?;
        }
    }
    Ok(())
}
