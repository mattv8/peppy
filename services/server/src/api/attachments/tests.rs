use super::*;

#[test]
fn parses_single_byte_ranges() {
    assert_eq!(
        parse_single_range("bytes=2-5", 10),
        ByteRange::Partial { start: 2, end: 5 }
    );
    assert_eq!(
        parse_single_range("bytes=7-", 10),
        ByteRange::Partial { start: 7, end: 9 }
    );
    assert_eq!(
        parse_single_range("bytes=-3", 10),
        ByteRange::Partial { start: 7, end: 9 }
    );
    assert_eq!(
        parse_single_range("Bytes=2-5", 10),
        ByteRange::Partial { start: 2, end: 5 }
    );
    assert_eq!(parse_single_range("items=2-5", 10), ByteRange::Full);
}

#[test]
fn rejects_invalid_or_unsatisfiable_byte_ranges() {
    for value in [
        "bytes=",
        "bytes=3-2",
        "bytes=10-",
        "bytes=-0",
        "bytes=+2-+5",
        "bytes=-+3",
        "bytes=0-1,3-4",
    ] {
        assert_eq!(parse_single_range(value, 10), ByteRange::Invalid);
    }
    assert_eq!(parse_single_range("bytes=0-0", 0), ByteRange::Invalid);
}

#[test]
fn rejects_repeated_range_headers() {
    let mut headers = HeaderMap::new();
    headers.append("range", "bytes=0-1".parse().unwrap());
    headers.append("range", "bytes=3-4".parse().unwrap());
    assert_eq!(parse_range_headers(&headers, 10), ByteRange::Invalid);
}

#[test]
fn delete_backoff_grows_and_is_capped() {
    assert_eq!(delete_backoff_seconds(0), 1);
    assert_eq!(delete_backoff_seconds(3), 8);
    assert_eq!(delete_backoff_seconds(12), MAX_DELETE_BACKOFF_SECONDS);
    assert_eq!(delete_backoff_seconds(i32::MAX), MAX_DELETE_BACKOFF_SECONDS);
    assert_eq!(delete_backoff_seconds(-5), 1);
}

#[test]
fn public_names_and_media_are_restricted() {
    assert_eq!(
        safe_public_name("../photo.png").as_deref(),
        Some("photo.png")
    );
    assert_eq!(safe_public_name(".."), None);
    assert_eq!(image_media_type(b"<svg/>"), None);
    assert_eq!(image_media_type(b"\x89PNG\r\n\x1a\nx"), Some("image/png"));
}

#[cfg(unix)]
#[test]
fn concurrent_spool_directory_initialization_returns_one_path() {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                spool_dir().unwrap()
            })
        })
        .collect();
    barrier.wait();
    let paths: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(paths[0], paths[1]);
}

#[cfg(unix)]
#[tokio::test]
async fn spool_directory_and_files_are_private() {
    use std::os::unix::fs::MetadataExt;

    let (first, second) = tokio::join!(Spool::create(), Spool::create());
    let first = first.unwrap();
    let second = second.unwrap();
    let directory = first.path.parent().unwrap();
    assert_eq!(directory, second.path.parent().unwrap());
    let name = directory.file_name().unwrap().to_str().unwrap();
    let suffix = name
        .strip_prefix(&format!("peppy-spool-{}-", std::process::id()))
        .expect("spool directory must include the process ID");
    assert_eq!(suffix.len(), 32);
    assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let metadata = std::fs::symlink_metadata(directory).unwrap();
    assert!(metadata.file_type().is_dir());
    assert!(!metadata.file_type().is_symlink());
    assert_eq!(metadata.mode() & 0o7777, 0o700);
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    assert!(uid.status.success());
    let uid: u32 = std::str::from_utf8(&uid.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(metadata.uid(), uid);
    assert_eq!(
        std::fs::metadata(&first.path).unwrap().mode() & 0o7777,
        0o600
    );
}

#[tokio::test]
async fn spool_file_is_removed_when_dropped_mid_request() {
    let spool = Spool::create().await.unwrap();
    let path = spool.path.clone();
    assert!(path.exists());
    drop(spool);
    assert!(!path.exists());
}
