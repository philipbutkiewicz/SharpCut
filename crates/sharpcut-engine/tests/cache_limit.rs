use sharpcut_engine::cache::{CacheDisk, limit, limit_bytes};

const GB: u64 = 1 << 30;

fn disk(total: Option<u64>, free: Option<u64>, used: u64) -> CacheDisk {
    CacheDisk { total, free, used }
}

#[test]
fn percent_of_the_disk() {
    let d = disk(Some(1000 * GB), Some(500 * GB), 0);
    assert_eq!(limit_bytes(5, &d), 50 * GB);
    assert_eq!(limit_bytes(0, &d), 10 * GB, "at least 1 %");
    assert_eq!(limit_bytes(500, &d), 500 * GB, "no more than is free");
}

#[test]
fn never_more_than_free_and_already_used() {
    let d = disk(Some(1000 * GB), Some(10 * GB), 3 * GB);
    assert_eq!(limit_bytes(5, &d), 13 * GB);
}

#[test]
fn unknown_disk_size_falls_back_to_five_gigabytes() {
    assert_eq!(limit_bytes(20, &disk(None, None, 0)), 5 * GB);
    assert_eq!(limit_bytes(20, &disk(None, Some(GB), GB)), 2 * GB);
}

#[test]
fn says_when_free_space_holds_it_down() {
    let d = disk(Some(1000 * GB), Some(100 * GB), 0);
    assert_eq!(limit(10, &d), (100 * GB, false));
    assert_eq!(limit(20, &d), (100 * GB, true));
}
