//! The Code Mode snapshot file store (`snapshot-file.test.ts`, 2.4.5): `<cache>/codemode/<runID>.snapshot`, its
//! format checks, and the sweep's keep, retention and grace rules.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use oc_core::codemode_snapshots::{Error, Header, Store, DIRECTORY, MAGIC, MAX_BYTES, VERSION};
use serde_json::json;

fn header(run_id: &str) -> Header {
    Header {
        fingerprint: "build-fingerprint".into(),
        run_id: run_id.into(),
        session_id: "ses_test".into(),
        state: json!({
            "steps": [{ "key": "call_1", "status": "completed" }],
            "rows": { "call_1": { "attempts": 1 } },
            "diffs": { "src/app.ts": "baseline" },
        }),
    }
}

fn snapshot(root: &Path, run_id: &str) -> PathBuf {
    root.join(format!("{run_id}.snapshot"))
}

/// A file in the snapshot format around `json`, which needn't be valid JSON or UTF-8.
fn raw_snapshot(json: &[u8]) -> Vec<u8> {
    let mut content = MAGIC.as_bytes().to_vec();
    content.push(VERSION);
    content.extend_from_slice(&(json.len() as u32).to_le_bytes());
    content.extend_from_slice(json);
    content.push(1);
    content
}

fn age(file: &Path, by: Duration) {
    let at = SystemTime::now() - by;
    std::fs::File::options().write(true).open(file).unwrap().set_modified(at).unwrap();
}

fn store() -> (tempfile::TempDir, Store, PathBuf) {
    let cache = tempfile::tempdir().unwrap();
    let store = Store::new(cache.path());
    let root = cache.path().join(DIRECTORY);
    (cache, store, root)
}

fn keep(ids: &[&str]) -> impl FnOnce() -> Option<HashSet<String>> {
    let ids: HashSet<String> = ids.iter().map(|id| id.to_string()).collect();
    move || Some(ids)
}

#[test]
fn round_trips_the_header_and_the_snapshot_bytes() {
    let (_cache, store, root) = store();
    store.write("run_1", &header("run_1"), &[1, 2, 3]).unwrap();
    let saved = store.read("run_1").unwrap();
    assert_eq!(saved.header, header("run_1"));
    assert_eq!(saved.bytes, vec![1, 2, 3]);
    // Its directory is under the cache directory.
    assert!(snapshot(&root, "run_1").is_file());
}

#[test]
fn reads_a_missing_file_as_none_and_removes_a_file_without_failing() {
    let (_cache, store, root) = store();
    assert!(store.read("run_missing").is_none());
    store.remove("run_missing");
    store.write("run_gone", &header("run_gone"), &[1]).unwrap();
    store.remove("run_gone");
    assert!(!snapshot(&root, "run_gone").exists());
    assert!(store.read("run_gone").is_none());
}

#[test]
fn reads_a_truncated_foreign_or_newer_file_as_none_and_deletes_it() {
    let (_cache, store, root) = store();
    let file = snapshot(&root, "run_bad");
    store.write("run_bad", &header("run_bad"), &[1, 2, 3]).unwrap();
    let valid = std::fs::read(&file).unwrap();
    let mut foreign = valid.clone();
    foreign[0] += 1;
    let mut newer = valid.clone();
    newer[MAGIC.len()] = VERSION + 1;
    for bytes in [valid[..16].to_vec(), valid[..MAGIC.len() + 9].to_vec(), foreign, newer] {
        store.write("run_bad", &header("run_bad"), &[1, 2, 3]).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        assert!(store.read("run_bad").is_none());
        assert!(!file.exists());
    }
    store.write("run_bad", &header("run_bad"), &[1, 2, 3]).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_len(MAX_BYTES as u64 + 1).unwrap();
    assert!(store.read("run_bad").is_none());
    assert!(!file.exists());
}

#[test]
fn leaves_no_temporary_or_partial_file_when_the_write_cannot_replace_its_destination() {
    let (_cache, store, root) = store();
    std::fs::create_dir_all(snapshot(&root, "run_blocked")).unwrap();
    std::fs::write(snapshot(&root, "run_blocked").join("inside"), "x").unwrap();
    let error = store.write("run_blocked", &header("run_blocked"), &[1, 2, 3]).unwrap_err();
    assert!(matches!(error, Error::Write { .. }), "{error}");
    assert_eq!(error.to_string(), "Could not save Code Mode snapshot \"run_blocked\"");
    let names: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names, ["run_blocked.snapshot"]);
}

#[test]
fn refuses_a_snapshot_over_the_size_cap_without_writing_a_file() {
    let (_cache, store, root) = store();
    let bytes = vec![0u8; MAX_BYTES + 1];
    let error = store.write("run_large", &header("run_large"), &bytes).unwrap_err();
    let Error::TooLarge { size, max } = error else { panic!("{error}") };
    assert!(size > MAX_BYTES);
    assert_eq!(max, MAX_BYTES);
    assert!(!snapshot(&root, "run_large").exists());
}

#[test]
fn sweeps_unkept_and_expired_files_and_only_old_temporary_files() {
    let (_cache, store, root) = store();
    for id in ["run_keep", "run_drop", "run_expired"] {
        store.write(id, &header(id), &[1]).unwrap();
    }
    age(&snapshot(&root, "run_drop"), Duration::from_secs(2 * 3600));
    let partial = root.join("run_partial.tmp");
    let writing = root.join("run_writing.tmp");
    std::fs::write(&partial, "partial").unwrap();
    std::fs::write(&writing, "being written").unwrap();
    std::fs::write(root.join("notes.txt"), "not a snapshot").unwrap();
    age(&snapshot(&root, "run_expired"), Duration::from_secs(8 * 24 * 3600));
    age(&partial, Duration::from_secs(2 * 3600));

    store.sweep(keep(&["run_keep"]), None);

    assert!(snapshot(&root, "run_keep").exists());
    assert!(!snapshot(&root, "run_drop").exists());
    assert!(!snapshot(&root, "run_expired").exists());
    assert!(!partial.exists());
    assert!(writing.exists());
    assert!(root.join("notes.txt").exists());
}

#[test]
fn refuses_unsafe_run_ids_on_write_read_and_remove() {
    let (cache, store, root) = store();
    // A file outside the directory that an unsafe ID would reach.
    std::fs::write(cache.path().join("outside.snapshot"), "x").unwrap();
    for id in ["", ".", "..", "../outside", "a/b", "a\\b", "a\0b"] {
        assert!(matches!(store.write(id, &header(id), &[1]), Err(Error::Write { .. })), "{id:?}");
        assert!(store.read(id).is_none());
        store.remove(id);
    }
    assert!(cache.path().join("outside.snapshot").exists());
    assert!(!root.exists() || std::fs::read_dir(&root).unwrap().next().is_none());
}

#[test]
fn overwrites_a_run_ids_snapshot() {
    let (_cache, store, _root) = store();
    store.write("run_over", &header("run_over"), &[1]).unwrap();
    store.write("run_over", &header("run_over"), &[2, 3]).unwrap();
    assert_eq!(store.read("run_over").unwrap().bytes, vec![2, 3]);
}

#[test]
fn reads_a_header_that_is_bad_json_invalid_empty_or_not_utf8_as_none_and_deletes_it() {
    let (_cache, store, root) = store();
    let file = snapshot(&root, "run_header");
    let valid = serde_json::to_vec(&header("run_header")).unwrap();
    let mut invalid_utf8 = valid[..16].to_vec();
    invalid_utf8.push(0xff);
    invalid_utf8.extend_from_slice(&valid[16..]);
    for json in [b"{not json".to_vec(), serde_json::to_vec(&json!({ "runID": "run_header" })).unwrap(), Vec::new(), invalid_utf8] {
        store.write("run_header", &header("run_header"), &[1]).unwrap();
        std::fs::write(&file, raw_snapshot(&json)).unwrap();
        assert!(store.read("run_header").is_none());
        assert!(!file.exists());
    }
}

#[test]
fn reads_a_snapshot_whose_header_names_another_run_as_none_and_deletes_it() {
    let (_cache, store, root) = store();
    store.write("run_a", &header("run_a"), &[1]).unwrap();
    std::fs::copy(snapshot(&root, "run_a"), snapshot(&root, "run_b")).unwrap();
    assert!(store.read("run_b").is_none());
    assert!(!snapshot(&root, "run_b").exists());
    assert!(store.read("run_a").is_some());
}

#[test]
fn keeps_an_unkept_snapshot_written_within_the_grace_window() {
    let (_cache, store, root) = store();
    store.write("run_fresh", &header("run_fresh"), &[1]).unwrap();
    store.sweep(keep(&[]), None);
    assert!(snapshot(&root, "run_fresh").exists());
}

#[test]
fn sweeps_with_a_custom_max_age() {
    let (_cache, store, root) = store();
    store.write("run_hour", &header("run_hour"), &[1]).unwrap();
    age(&snapshot(&root, "run_hour"), Duration::from_secs(2 * 3600));
    store.sweep(keep(&["run_hour"]), Some(Duration::from_secs(3 * 3600)));
    assert!(snapshot(&root, "run_hour").exists());
    store.sweep(keep(&["run_hour"]), Some(Duration::from_secs(3600)));
    assert!(!snapshot(&root, "run_hour").exists());
}

#[test]
fn does_not_evaluate_keep_when_there_is_no_snapshot_or_temporary_file() {
    let (_cache, store, root) = store();
    store.sweep(|| panic!("keep should not run"), None);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), "not a snapshot").unwrap();
    store.sweep(|| panic!("keep should not run"), None);
}

#[test]
fn sweeps_before_the_directory_exists() {
    let (_cache, store, root) = store();
    store.sweep(keep(&[]), None);
    assert!(!root.exists());
}

/// A keep that fails (a database error) deletes nothing.
#[test]
fn a_failed_keep_deletes_nothing() {
    let (_cache, store, root) = store();
    store.write("run_old", &header("run_old"), &[1]).unwrap();
    age(&snapshot(&root, "run_old"), Duration::from_secs(8 * 24 * 3600));
    store.sweep(|| None, None);
    assert!(snapshot(&root, "run_old").exists());
}

#[cfg(unix)]
#[test]
fn keeps_a_file_it_could_not_read() {
    let (_cache, store, root) = store();
    let target = root.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, snapshot(&root, "run_unreadable")).unwrap();
    assert!(store.read("run_unreadable").is_none());
    assert!(std::fs::symlink_metadata(snapshot(&root, "run_unreadable")).is_ok());
}

#[cfg(unix)]
#[test]
fn reads_an_entry_that_is_not_a_regular_file_as_none_without_opening_it() {
    let (_cache, store, root) = store();
    std::fs::create_dir_all(&root).unwrap();
    let fifo = snapshot(&root, "run_fifo");
    let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // Reading a FIFO with no writer would block forever.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    assert!(store.read("run_fifo").is_none());
    assert!(fifo.exists());
}

#[cfg(unix)]
#[test]
fn keeps_the_snapshot_directory_and_file_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let (_cache, store, root) = store();
    store.write("run_private", &header("run_private"), &[1]).unwrap();
    assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(snapshot(&root, "run_private")).unwrap().permissions().mode() & 0o777, 0o600);
}
