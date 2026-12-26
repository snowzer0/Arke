use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Target {
    #[default]
    Files,
    Folders,
    Both,
}

pub(super) struct Item {
    pub path: PathBuf,
    pub folder: bool,
    pub checked: bool,
    pub preview: String,
    pub error: Option<String>,
}

pub(super) struct Listing {
    pub items: Vec<Item>,
    // Include non-target siblings too: a file must never replace a folder or vice versa.
    pub occupied: HashSet<PathBuf>,
}

fn key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

pub(super) fn scan(
    fs: &dyn arke_core::Fs,
    root: &Path,
    target: Target,
    recursive: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Listing, String> {
    let mut dirs = vec![root.to_path_buf()];
    let mut items = Vec::new();
    let mut occupied = HashSet::new();
    while let Some(dir) = dirs.pop() {
        let entries = fs
            .read_dir(&dir)
            .map_err(|e| format!("{}：{e}", dir.display()))?;
        for entry in entries {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("已取消".into());
            }
            let entry = entry.map_err(|e| format!("{}：{e}", dir.display()))?;
            let path = dir.join(&*entry.name);
            occupied.insert(key(&path));
            let folder = entry.is_dir_like();
            // Do not descend through junctions or symlinks, which can loop or leave the root.
            if recursive && entry.kind == arke_core::EntryKind::Dir {
                dirs.push(path.clone());
            }
            if target == Target::Both || (target == Target::Folders) == folder {
                items.push(Item {
                    path,
                    folder,
                    checked: true,
                    preview: String::new(),
                    error: None,
                });
            }
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Listing { items, occupied })
}

#[derive(Default)]
pub(super) struct Rules {
    pub pattern: String,
    pub start: u64,
    pub step: u64,
    pub digits: usize,
    pub pad: bool,
    pub letters: bool,
    pub upper: bool,
    pub extension: String,
    pub case: usize,
    pub resolve: bool,
    pub find: String,
    pub replace: String,
    pub replace_ext: bool,
    pub prefix: String,
    pub suffix: String,
    pub insert: String,
    pub insert_at: usize,
    pub add_ext: bool,
    pub remove: String,
    pub remove_at: usize,
    pub count: usize,
    pub remove_ext: bool,
}

fn split(name: &str, folder: bool) -> (&str, &str) {
    if folder {
        return (name, "");
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    name.split_at(stem.len())
}

fn offset(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(at, _)| at)
}

impl Rules {
    fn number(&self, index: usize) -> String {
        let mut n = self.start + self.step * index as u64;
        if !self.letters {
            return if self.pad {
                format!("{n:0width$}", width = self.digits)
            } else {
                n.to_string()
            };
        }
        let mut result = Vec::new();
        while n > 0 {
            n -= 1;
            result.push(char::from(
                if self.upper { b'A' } else { b'a' } + (n % 26) as u8,
            ));
            n /= 26;
        }
        result.into_iter().rev().collect()
    }

    fn name(&self, original: &str, folder: bool, index: usize) -> String {
        let (stem, ext) = split(original, folder);
        let pattern = if self.pattern.is_empty() {
            "*"
        } else {
            &self.pattern
        };
        let number = self.number(index);
        let mut name = String::new();
        for ch in pattern.chars() {
            match ch {
                '*' => name.push_str(stem),
                '#' => name.push_str(&number),
                _ => name.push(ch),
            }
        }
        let mut ext = ext.to_owned();
        if self.replace_ext {
            name.push_str(&ext);
            ext.clear();
        }
        if !self.find.is_empty() {
            name = name.replace(&self.find, &self.replace);
        }
        if self.add_ext {
            name.push_str(&ext);
            ext.clear();
        }
        name.insert_str(offset(&name, self.insert_at - 1), &self.insert);
        name.insert_str(0, &self.prefix);
        name.push_str(&self.suffix);
        if self.add_ext || self.replace_ext {
            let (base, suffix) = split(&name, folder);
            ext = suffix.to_owned();
            name = base.to_owned();
        }
        if self.remove_ext {
            name.push_str(&ext);
            ext.clear();
        }
        if !self.remove.is_empty() {
            name = name.replace(&self.remove, "");
        }
        let start = self.remove_at - 1;
        let range = offset(&name, start)..offset(&name, start + self.count);
        name.replace_range(range, "");
        if self.remove_ext {
            let (base, suffix) = split(&name, folder);
            ext = suffix.to_owned();
            name = base.to_owned();
        }
        match self.case {
            1 | 3 => name = name.to_lowercase(),
            4 | 6 => name = name.to_uppercase(),
            _ => {}
        }
        match self.case {
            2 | 3 => ext = ext.to_lowercase(),
            5 | 6 => ext = ext.to_uppercase(),
            _ => {}
        }
        let override_ext = self.extension.trim().trim_start_matches('.');
        if !folder && !override_ext.is_empty() {
            ext = format!(".{override_ext}");
        }
        name.push_str(&ext);
        name.chars()
            .map(|ch| {
                if ch.is_control() || r#"\/:*?"<>|"#.contains(ch) {
                    '_'
                } else {
                    ch
                }
            })
            .collect()
    }

    pub(super) fn preview(&self, listing: &mut Listing) -> usize {
        let mut claimed = HashSet::new();
        let mut index = 0;
        let mut changed = 0;
        for item in &mut listing.items {
            let original = item.path.file_name().unwrap_or_default().to_string_lossy();
            item.error = None;
            if !item.checked {
                item.preview = original.into_owned();
                continue;
            }
            let mut name = self.name(&original, item.folder, index);
            index += 1;
            let own = key(&item.path);
            let taken = |candidate: &str| {
                let target = key(&item.path.with_file_name(candidate));
                (target != own && listing.occupied.contains(&target)) || claimed.contains(&target)
            };
            if self.resolve && taken(&name) {
                let (stem, ext) = split(&name, item.folder);
                let mut n = 1;
                loop {
                    let candidate = format!("{stem}({n}){ext}");
                    if !taken(&candidate) {
                        name = candidate;
                        break;
                    }
                    n += 1;
                }
            }
            if let Err(error) = arke_core::path::validate_file_name(&name) {
                item.error = Some(error.to_string());
            } else if taken(&name) {
                item.error = Some("名称冲突".into());
            } else {
                claimed.insert(key(&item.path.with_file_name(&name)));
            }
            changed += usize::from(name != original);
            item.preview = name;
        }
        changed
    }
}
