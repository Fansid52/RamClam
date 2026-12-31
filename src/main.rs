//! rustboost: a small, reversible Windows optimizer.

use std::collections::HashSet;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, thread};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

/// (registry key under HKCU, value name, optimized value, description)
const TWEAKS: &[(&str, &str, u32, &str)] = &[
    (r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency", 0, "Disable transparency"),
    (r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "TaskbarAnimations", 0, "Disable taskbar animations"),
    (r"Software\Microsoft\Windows\CurrentVersion\GameDVR", "AppCaptureEnabled", 0, "Disable game capture"),
    (r"System\GameConfigStore", "GameDVR_Enabled", 0, "Disable Game DVR"),
    (r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", 0, "Disable advertising ID"),
    (r"Software\Microsoft\Windows\CurrentVersion\Search", "BingSearchEnabled", 0, "Disable web results in Start"),
    (r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SilentInstalledAppsEnabled", 0, "Block silent app installs"),
];

fn backup_path() -> io::Result<PathBuf> {
    let base = env::var_os("LOCALAPPDATA")
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "LOCALAPPDATA not set"))?;
    let dir = PathBuf::from(base).join("rustboost");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("backup.txt"))
}

/// Saves each original value before changing it, so `revert` can restore it.
fn apply() -> io::Result<()> {
    let file = backup_path()?;
    let mut backup = match fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    for &(path, name, value, desc) in TWEAKS {
        let (key, _) = hkcu.create_subkey(path)?;
        let old = match key.get_value::<u32, _>(name) {
            Ok(v) => v.to_string(),
            Err(e) if e.kind() == ErrorKind::NotFound => "none".into(),
            Err(e) => {
                println!("[skip] {desc}: {e}");
                continue;
            }
        };
        let id = format!("{path}|{name}|");
        if !backup.lines().any(|l| l.starts_with(&id)) {
            backup.push_str(&format!("{id}{old}\n"));
            fs::write(&file, &backup)?; // written before the change
        }
        key.set_value(name, &value)?;
        println!("[ok] {desc}");
    }
    println!("Sign out and back in to apply everything.");
    Ok(())
}

fn revert() -> io::Result<()> {
    let file = backup_path()?;
    let backup = fs::read_to_string(&file)?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    for line in backup.lines() {
        let mut parts = line.split('|');
        let (Some(path), Some(name), Some(old)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (key, _) = hkcu.create_subkey(path)?;
        match old.parse::<u32>() {
            Ok(v) => key.set_value(name, &v)?,
            Err(_) => match key.delete_value(name) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            },
        }
        println!("[restored] {name}");
    }
    fs::remove_file(file)
}

/// Removes temp files older than one day. Links and junctions are never followed.
fn clean_dir(dir: &Path, delete: bool, files: &mut u64, bytes: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            clean_dir(&path, delete, files, bytes);
        } else if kind.is_file() {
            let Ok(meta) = entry.metadata() else { continue };
            let old = meta
                .modified()
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age > Duration::from_secs(86_400));
            if old && (!delete || fs::remove_file(&path).is_ok()) {
                *files += 1;
                *bytes += meta.len();
            }
        }
    }
}

fn clean(delete: bool) {
    let (mut files, mut bytes) = (0, 0);
    clean_dir(&env::temp_dir(), delete, &mut files, &mut bytes);
    let verb = if delete { "Deleted" } else { "Would delete" };
    println!("{verb} {files} files ({:.1} MB)", bytes as f64 / 1_048_576.0);
    if !delete {
        println!("Run `rustboost clean --yes` to delete them.");
    }
}

fn walk(dir: &Path, needle: &str, hits: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().to_lowercase().contains(needle) {
            hits.push(entry.path());
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&entry.path(), needle, hits);
        }
    }
}

/// Parallel file-name search: one thread per group of top-level folders.
fn find(needle: &str, root: &Path) -> io::Result<()> {
    let start = Instant::now();
    let needle = needle.to_lowercase();
    let mut hits = Vec::new();
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)?.flatten() {
        if entry.file_name().to_string_lossy().to_lowercase().contains(&needle) {
            hits.push(entry.path());
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(entry.path());
        }
    }
    let n = thread::available_parallelism().map_or(4, |n| n.get());
    let size = dirs.len().div_ceil(n).max(1);
    thread::scope(|s| {
        let workers: Vec<_> = dirs
            .chunks(size)
            .map(|chunk| {
                let needle = &needle;
                s.spawn(move || {
                    let mut found = Vec::new();
                    for d in chunk {
                        walk(d, needle, &mut found);
                    }
                    found
                })
            })
            .collect();
        for w in workers {
            hits.extend(w.join().unwrap_or_default());
        }
    });
    let unique: HashSet<_> = hits.into_iter().collect();
    let mut out = io::stdout().lock();
    for p in &unique {
        writeln!(out, "{}", p.display())?;
    }
    writeln!(out, "{} matches in {:.2?}", unique.len(), start.elapsed())
}

#[repr(C)]
#[derive(Default)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    rest: [u64; 5],
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
}

fn status() -> io::Result<()> {
    let mut m = MemoryStatus {
        length: std::mem::size_of::<MemoryStatus>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` matches MEMORYSTATUSEX and `length` is set.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let gb = |b: u64| b as f64 / 1_073_741_824.0;
    println!("RAM: {}% used, {:.1} of {:.1} GB free", m.load, gb(m.avail_phys), gb(m.total_phys));
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["status"] => status()?,
        ["clean"] => clean(false),
        ["clean", "--yes"] => clean(true),
        ["apply"] => apply()?,
        ["revert"] => revert()?,
        ["find", name] => find(name, Path::new("."))?,
        ["find", name, root] => find(name, Path::new(root))?,
        _ => println!("Usage: rustboost status | clean [--yes] | apply | revert | find <name> [folder]"),
    }
    Ok(())
}