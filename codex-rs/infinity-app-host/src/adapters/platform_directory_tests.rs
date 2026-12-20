use super::*;
use pretty_assertions::assert_eq;

#[test]
#[cfg(unix)]
fn lists_real_directories_with_hidden_names_and_symlinks() {
    let root = tempfile::tempdir().expect("临时目录");
    std::fs::create_dir(root.path().join(".hidden")).unwrap();
    std::fs::create_dir(root.path().join("a'\n b")).unwrap();
    std::fs::write(root.path().join("file"), "content").unwrap();
    std::os::unix::fs::symlink(root.path().join(".hidden"), root.path().join("link")).unwrap();
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", LIST_DIRECTORY, "directory-reader"])
        .arg(root.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let mut entries = parse_listing(&output.stdout)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.file_name, entry.is_directory, entry.is_file))
        .collect::<Vec<_>>();
    entries.sort();
    assert_eq!(
        entries,
        vec![
            (".hidden".into(), true, false),
            ("a'\n b".into(), true, false),
            ("file".into(), false, true),
            ("link".into(), true, false)
        ]
    );
}

struct DirectoryCallback {
    polls: std::sync::atomic::AtomicUsize,
    releases: std::sync::atomic::AtomicUsize,
}

impl PlatformCommandCallback for DirectoryCallback {
    fn start(&self, request: PlatformCommandRequest) -> PlatformCommandStartOutcome {
        assert_eq!(request.thread_id, None);
        assert_eq!(request.argv.last().unwrap(), "/tmp");
        PlatformCommandStartOutcome::Started
    }
    fn poll(&self, request: PlatformCommandPollRequest) -> PlatformCommandPollOutcome {
        if self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            assert_eq!(request.stdout_offset, 0);
            PlatformCommandPollOutcome::Running {
                stdout: b"d\0fol".to_vec(),
                stderr: vec![],
            }
        } else {
            assert_eq!(request.stdout_offset, 5);
            PlatformCommandPollOutcome::Completed {
                stdout: b"der\0".to_vec(),
                stderr: vec![],
                exit_code: 0,
            }
        }
    }
    fn release(
        &self,
        _: String,
    ) -> super::super::platform_command_transport::PlatformCommandReleaseOutcome {
        self.releases
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::super::platform_command_transport::PlatformCommandReleaseOutcome::Released
    }
}

#[tokio::test]
async fn collects_incremental_directory_output_and_releases_the_command() {
    let callback = Arc::new(DirectoryCallback {
        polls: 0.into(),
        releases: 0.into(),
    });
    let reader = PlatformDirectoryReader {
        callback: callback.clone(),
        shell: "/bin/sh".into(),
        environment: HashMap::new(),
    };
    let entries = reader
        .read(&PathUri::from_host_native_path("/tmp").unwrap())
        .await
        .unwrap();
    assert_eq!(entries[0].file_name, "folder");
    assert!(entries[0].is_directory);
    tokio::time::timeout(Duration::from_secs(1), async {
        while callback.releases.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("释放回调应执行");
}

#[test]
fn missing_directory_is_an_error_not_an_empty_listing() {
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", LIST_DIRECTORY, "directory-reader"])
        .arg(root.path().join("missing"))
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn rejects_incomplete_transport_output() {
    assert!(parse_listing(b"d\0folder").is_err());
    assert!(parse_listing(b"d\0").is_err());
    assert!(parse_listing(b"x\0folder\0").is_err());
    assert!(parse_listing(b"").unwrap().is_empty());
}
