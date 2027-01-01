//! With a stand-in for the setup script's shell that writes the file it is
//! asked for: `makes` holds what it does.

use super::*;

struct Fixture {
    directory: tempfile::TempDir,
    downloads: Downloads,
}

impl Fixture {
    fn new(makes: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::open(directory.path().join("device-downloads"));
        downloads.shell = shell(directory.path(), makes);
        Self {
            directory,
            downloads,
        }
    }

    fn kept(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.downloads.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn asked(&self) -> Vec<String> {
        let asked = std::fs::read_to_string(self.directory.path().join("asked"));
        asked
            .unwrap_or_default()
            .lines()
            .map(ToString::to_string)
            .collect()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.downloads.directory.join(name)
    }
}

/// A program at DIRECTORY that notes what it is asked and then runs MAKES, with
/// the file to make in `$file`.
pub(in super::super) fn shell(directory: &Path, makes: &str) -> PathBuf {
    let path = directory.join("shell");
    let text = format!(
        "#!/bin/sh\ncat >/dev/null\nshift 2\nd=$(dirname \"$0\")\nfor file; do :; done\nall=\"$*\"\necho \"${{all% *}}\" >>\"$d/asked\"\n{makes}\n"
    );
    // Written by another process, as the stand-in for `ssh` is.
    let done = std::process::Command::new("sh")
        .args(["-c", "printf %s \"$1\" >\"$0\" && chmod 700 \"$0\""])
        .args([path.as_os_str(), text.as_ref()])
        .status()
        .unwrap();
    assert!(done.success());
    path
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

#[tokio::test]
async fn a_kit_is_downloaded_once_for_each_kind_of_device() {
    let fixture = Fixture::new("printf \"$2\" >\"$file\"");
    let downloads = &fixture.downloads;
    let (one, two) = tokio::join!(downloads.kit("linux-x64"), downloads.kit("linux-x64"));
    for parcel in [one.unwrap(), two.unwrap()] {
        assert_eq!(parcel.digest, sha256(b"linux-x64"));
        let sent = std::io::read_to_string(parcel.file).unwrap();
        assert_eq!(sent, "linux-x64", "from its start");
    }
    downloads.kit("darwin-arm64").await.unwrap();
    // Another Labby after this one has it too.
    let mut next = Downloads::open(downloads.directory.clone());
    next.shell = "false".into();
    next.kit("linux-x64").await.unwrap();
    assert_eq!(fixture.asked(), ["kit linux-x64", "kit darwin-arm64"]);
    assert_eq!(next.view()["bytes"], 9 + 12 + 2 * 64);
}

#[tokio::test]
async fn what_changed_on_disk_is_never_sent() {
    let fixture = Fixture::new("printf good >\"$file\"");
    fixture.downloads.kit("linux-x64").await.unwrap();
    let path = fixture.path(&kit_name("linux-x64"));
    std::fs::write(&path, "evil").unwrap();
    let again = fixture.downloads.kit("linux-x64").await.unwrap();
    assert_eq!(again.digest, sha256(b"good"));
    // So is one whose digest was not written before Labby stopped.
    std::fs::remove_file(digest_of(&path)).unwrap();
    fixture.downloads.kit("linux-x64").await.unwrap();
    assert_eq!(fixture.asked().len(), 3);
}

#[tokio::test]
async fn a_download_that_fails_says_why_and_leaves_nothing() {
    let fixture =
        Fixture::new("printf half >\"$file\"\necho 'error download_failed npm is away'\nexit 1");
    let error = fixture.downloads.kit("linux-x64").await.unwrap_err();
    assert_eq!(error.kind(), "device_download_failed");
    assert_eq!(error.user_message(), "npm is away");
    let error = fixture.downloads.kit("linux-x64").await.unwrap_err();
    assert_eq!(error.user_message(), "npm is away", "it is tried again");
}

#[tokio::test]
async fn a_release_that_is_not_there_is_none() {
    let fixture = Fixture::new(
        "case $2 in latest) printf last >\"$file\" ;; *) echo unreleased darwin-arm64; exit 1 ;; esac",
    );
    let downloads = &fixture.downloads;
    let own = downloads.labby(VERSION, "darwin-arm64").await;
    assert!(own.unwrap().is_none());
    for _ in 0..2 {
        let last = downloads.labby(LATEST, "darwin-arm64").await;
        assert_eq!(last.unwrap().unwrap().digest, sha256(b"last"));
    }
    assert_eq!(fixture.asked().len(), 2);
    // After a day there can be a newer one.
    let digest = digest_of(&fixture.path(&labby_name(LATEST, CHANNEL, "darwin-arm64")));
    let long_ago = SystemTime::now() - NEWEST_FOR - Duration::from_secs(1);
    let digest = File::options().append(true).open(digest).unwrap();
    digest.set_modified(long_ago).unwrap();
    downloads.labby(LATEST, "darwin-arm64").await.unwrap();
    assert_eq!(fixture.asked().len(), 3);
}

#[tokio::test]
async fn old_versions_and_what_was_cut_off_go() {
    let fixture = Fixture::new("printf new >\"$file\"");
    std::fs::create_dir_all(fixture.path("kit-0123456789ab-linux-x64.part/node")).unwrap();
    let kit = kit_name("linux-x64");
    for name in ["kit-0123456789ab-linux-x64", "labby-v1.0.0-linux-x64", &kit] {
        std::fs::write(fixture.path(name), "old").unwrap();
        std::fs::write(digest_of(&fixture.path(name)), "digest").unwrap();
    }
    std::fs::write(digest_of(&fixture.path(&kit_name("linux-arm64"))), "alone").unwrap();
    std::fs::create_dir(part_of(&fixture.path(&kit))).unwrap();
    drop(Downloads::open(fixture.downloads.directory.clone()));
    assert_eq!(fixture.kept(), [kit.clone(), format!("{kit}.sha256")]);
}

#[tokio::test]
async fn one_kind_of_device_does_not_wait_for_another() {
    let fixture = Fixture::new(
        "mkdir \"$file.part\"\ncase $2 in linux-x64) until [ -e \"$d/go\" ]; do sleep 0.05; done ;; esac\n[ -d \"$file.part\" ] || exit 1\nrmdir \"$file.part\"\nprintf \"$2\" >\"$file\"",
    );
    let downloads = &fixture.downloads;
    let slow = downloads.kit("linux-x64");
    let other = async {
        while !fixture.asked().contains(&"kit linux-x64".to_string()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let kit = tokio::time::timeout(Duration::from_secs(10), downloads.kit("darwin-arm64"));
        let kit = kit.await.expect("it waited").unwrap();
        std::fs::write(fixture.directory.path().join("go"), "").unwrap();
        kit
    };
    let (slow, other) = tokio::join!(slow, other);
    // Nor did the one that was done first tidy away what the other works in.
    assert_eq!(slow.unwrap().digest, sha256(b"linux-x64"));
    assert_eq!(other.digest, sha256(b"darwin-arm64"));
}

#[tokio::test]
async fn a_download_that_takes_too_long_ends_with_all_it_started() {
    let mut fixture = Fixture::new(
        "mkdir \"$file.part\"\n(sleep 2; echo late >\"$d/late\") &\nsleep 20\nprintf x >\"$file\"",
    );
    fixture.downloads.limit = Duration::from_secs(1);
    let error = fixture.downloads.kit("linux-x64").await.unwrap_err();
    assert_eq!(error.kind(), "device_unreachable");
    assert!(fixture.kept().is_empty(), "{:?}", fixture.kept());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!fixture.directory.path().join("late").exists());
}

#[test]
fn a_last_release_is_of_one_channel() {
    let [stable, dev] = ["stable", "dev"].map(|it| labby_name(LATEST, it, "linux-x64"));
    assert_ne!(stable, dev);
    assert!(names("linux-x64").contains(&labby_name(LATEST, CHANNEL, "linux-x64")));
}

#[tokio::test]
async fn what_was_used_longest_ago_makes_room() {
    let fixture = Fixture::new("printf 1234567890 >\"$file\"");
    let downloads = &fixture.downloads;
    let ago = |name: &str, seconds| {
        let file = File::options()
            .append(true)
            .open(fixture.path(name))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    };
    for platform in PLATFORMS {
        downloads.kit(platform).await.unwrap();
    }
    let [x64, arm64, mac] = PLATFORMS.map(kit_name);
    ago(&x64, 30);
    ago(&arm64, 20);
    ago(&mac, 10);
    // Used again, so another one is the oldest.
    downloads.kit("linux-x64").await.unwrap();
    downloads.tidy(20, None);
    let mut left = [&x64, &mac].map(|name| [name.clone(), format!("{name}.sha256")]);
    left.sort();
    assert_eq!(fixture.kept(), left.concat());
    // One that is larger than all there can be is still of use to its device.
    downloads.tidy(5, Some(&fixture.path(&mac)));
    assert_eq!(fixture.kept(), [mac.clone(), format!("{mac}.sha256")]);
}

#[test]
fn a_kit_is_named_after_every_version_in_it() {
    for pin in PINS {
        let lines = SETUP.lines().filter(|line| line.starts_with(pin));
        assert_eq!(lines.count(), 1, "{pin}");
    }
    let quoted = SETUP
        .lines()
        .filter(|line| line.contains("@agentclientprotocol/"));
    assert_eq!(quoted.count(), 2, "a version that no pin names");
}
