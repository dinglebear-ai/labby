use super::*;

fn allowed() -> StillAllowed {
    Arc::new(|| Box::pin(async { true }))
}

#[test]
fn a_watch_covers_its_folder_and_the_folders_inside_it() {
    assert!(covers("vml", "vml"));
    assert!(covers("vml", "vml/shots"));
    assert!(covers("vml/shots", "vml/shots/a/b"));
    assert!(!covers("vml", "vmlx"));
    assert!(!covers("vml", "other/vml"));
    assert!(!covers("vml/shots", "vml"));
    // The empty folder is "no folder", not "every folder".
    assert!(covers("", ""));
    assert!(!covers("", "vml"));
    assert!(!covers("vml", ""));
}

#[test]
fn watching_again_extends_and_expired_watches_are_dropped() {
    let watches = StashWatches::default();
    watches
        .watch("owner", "vml", "inbox", allowed(), 100, 200)
        .unwrap();
    watches
        .watch("owner", "vml", "inbox", allowed(), 150, 400)
        .unwrap();
    let told = watches.watchers("owner", "vml/shots", 150);
    assert_eq!(told.len(), 1);
    assert_eq!(
        (&*told[0].inbox, &*told[0].folder, told[0].remaining_seconds),
        ("inbox", "vml", 250)
    );
    // Another inbox on the same folder is its own watch.
    watches
        .watch("owner", "vml", "other", allowed(), 150, 160)
        .unwrap();
    assert_eq!(watches.watchers("owner", "vml", 150).len(), 2);
    assert_eq!(watches.watchers("owner", "vml", 160).len(), 1);
    assert_eq!(watches.watchers("owner", "elsewhere", 150).len(), 0);
    assert_eq!(watches.watchers("stranger", "vml", 150).len(), 0);
    assert!(watches.any("owner", 399));
    assert!(!watches.any("owner", 400));
    assert!(!watches.any("stranger", 150));
    assert!(watches.live(400).is_empty());
}

#[test]
fn watches_are_capped_for_one_owner_and_in_total() {
    let watches = StashWatches::default();
    for folder in 0..MAX_WATCHES_PER_OWNER {
        watches
            .watch("owner", &folder.to_string(), "inbox", allowed(), 0, 10)
            .unwrap();
    }
    assert_eq!(
        watches.watch("owner", "one-more", "inbox", allowed(), 0, 10),
        Err(WatchRefused::OwnerFull)
    );
    // A watch that exists can still be extended, and room comes back with time.
    watches
        .watch("owner", "0", "inbox", allowed(), 0, 20)
        .unwrap();
    watches
        .watch("owner", "one-more", "inbox", allowed(), 10, 20)
        .unwrap();

    let watches = StashWatches::default();
    for owner in 0..MAX_WATCHES {
        watches
            .watch(&owner.to_string(), "vml", "inbox", allowed(), 0, 10)
            .unwrap();
    }
    assert_eq!(
        watches.watch("late", "vml", "inbox", allowed(), 0, 10),
        Err(WatchRefused::Full)
    );
}
