use std::path::Path;

use sharpcut_engine::fs_profile::*;
use sharpcut_engine::naming::*;
use sharpcut_media::{Rational, Timestamp};

const TB: Rational = Rational::new(1, 1000);

const C0: ExportCounters = ExportCounters {
    export_count: 0,
    file_export_count: 0,
};

fn ms(v: i64) -> Timestamp {
    Timestamp::new(v, TB)
}

fn seg(from: i64, to: i64, number: usize, total: usize, label: &str) -> SegNameInfo {
    SegNameInfo {
        from: ms(from),
        to: ms(to),
        number,
        total,
        selected_number: number,
        label: label.to_string(),
    }
}

fn ctx(seg: Option<SegNameInfo>) -> NameContext {
    NameContext {
        filename: "movie".into(),
        ext: ".mp4".into(),
        seg,
        epoch_ms: 1_700_000_123_456,
        counters: ExportCounters {
            export_count: 3,
            file_export_count: 2,
        },
        fs: FsProfile::strictest(),
    }
}

fn two() -> Vec<SegNameInfo> {
    vec![seg(1500, 4000, 1, 2, ""), seg(10_000, 12_000, 2, 2, "")]
}

fn names_for(
    template: &str,
    source: &str,
    ext: &str,
    segs: &[SegNameInfo],
) -> Result<NamesResult, NamesError> {
    names_fs(template, source, ext, segs, &FsProfile::strictest())
}

fn names_fs(
    template: &str,
    source: &str,
    ext: &str,
    segs: &[SegNameInfo],
    fs: &FsProfile,
) -> Result<NamesResult, NamesError> {
    generate_cut_names(template, Path::new(source), ext, segs, 0, C0, fs)
}

fn san(name: &str) -> String {
    sanitise(name, &FsProfile::strictest())
}

fn issues(template: &str, segs: &[SegNameInfo]) -> Vec<TemplateIssue> {
    validate_template(
        template,
        segs,
        Path::new("/x/movie.mp4"),
        ".mp4",
        &FsProfile::strictest(),
    )
}

fn issue(kind: TemplateIssueKind, span: std::ops::Range<usize>) -> TemplateIssue {
    TemplateIssue { kind, span }
}

#[test]
fn default_template_two_segments() {
    let r = names_for(DEFAULT_CUT_TEMPLATE, "/x/movie.mp4", ".mp4", &two()).unwrap();
    assert_eq!(
        r.names,
        vec![
            "movie-00.00.01.500-00.00.04.000-seg01.mp4",
            "movie-00.00.10.000-00.00.12.000-seg02.mp4"
        ]
    );
    assert!(r.problems.is_empty());
}

#[test]
fn single_segment_has_empty_suffix() {
    let r = names_for(
        DEFAULT_CUT_TEMPLATE,
        "movie.mp4",
        ".mp4",
        &[seg(1500, 4000, 1, 1, "")],
    )
    .unwrap();
    assert_eq!(r.names, vec!["movie-00.00.01.500-00.00.04.000.mp4"]);
}

#[test]
fn labelled_segment_suffix() {
    let r = names_for(
        DEFAULT_CUT_TEMPLATE,
        "movie.mp4",
        ".mp4",
        &[seg(1500, 4000, 1, 2, "intro"), seg(5000, 6000, 2, 2, "")],
    )
    .unwrap();
    assert_eq!(r.names[0], "movie-00.00.01.500-00.00.04.000-intro.mp4");
    assert!(r.names[1].ends_with("-seg02.mp4"));
}

#[test]
fn v1_alias_template() {
    let c = ctx(Some(seg(1500, 4000, 1, 2, "")));
    assert_eq!(
        render("$(OriginalFn)_$(SegStart)-$(SegEnd).$(Ext)", &c).unwrap(),
        "movie_00.00.01.500-00.00.04.000.mp4"
    );
    assert_eq!(render("a-$(Timestamp)", &c).unwrap(), "a-1700000123");
}

#[test]
fn render_reports_first_issue() {
    let c = ctx(None);
    assert_eq!(
        render("${NOPE}", &c),
        Err(issue(
            TemplateIssueKind::UnknownVariable("NOPE".into()),
            0..7
        ))
    );
    assert_eq!(
        render("${filename}", &c).unwrap_err().kind,
        TemplateIssueKind::UnknownVariable("filename".into())
    );
    assert_eq!(
        render("$(Nope)", &c).unwrap_err().kind,
        TemplateIssueKind::UnknownVariable("Nope".into())
    );
    assert_eq!(
        render("${FILENAME", &c),
        Err(issue(TemplateIssueKind::Unterminated, 0..10))
    );
    assert_eq!(
        render("$(Ext", &c).unwrap_err().kind,
        TemplateIssueKind::Unterminated
    );
    assert_eq!(render("", &c).unwrap_err().kind, TemplateIssueKind::Empty);
    assert_eq!(
        render("${SEG_SUFFIX}", &c).unwrap_err().kind,
        TemplateIssueKind::Empty
    );
}

#[test]
fn unknown_variable_is_error_from_generate() {
    let e = names_for("${NOPE}${EXT}", "m.mp4", ".mp4", &two()).unwrap_err();
    assert_eq!(
        e,
        NamesError::Template(issue(
            TemplateIssueKind::UnknownVariable("NOPE".into()),
            0..7
        ))
    );
}

#[test]
fn unterminated_is_error_from_generate() {
    let e = names_for("${FILENAME}-${EXT", "m.mp4", ".mp4", &two()).unwrap_err();
    assert_eq!(
        e,
        NamesError::Template(issue(TemplateIssueKind::Unterminated, 12..17))
    );
}

#[test]
fn validate_valid_template_has_no_issues() {
    assert!(issues(DEFAULT_CUT_TEMPLATE, &two()).is_empty());
    assert!(issues("$(OriginalFn)_$(SegStart)-$(SegEnd)$(Ext)x", &two()).is_empty());
}

#[test]
fn default_templates_validate_clean() {
    let one = [seg(0, 1000, 1, 1, "")];
    let many: Vec<_> = (0..12)
        .map(|i| seg(i * 1000, i * 1000 + 500, i as usize + 1, 12, ""))
        .collect();
    assert!(issues(DEFAULT_CUT_TEMPLATE, &one).is_empty());
    assert!(issues(DEFAULT_CUT_TEMPLATE, &many).is_empty());
    for t in [
        DEFAULT_CUT_MERGED_TEMPLATE,
        DEFAULT_MERGED_TEMPLATE,
        DEFAULT_TRANSCODE_TEMPLATE,
    ] {
        assert!(issues(t, &one).is_empty(), "{t}");
    }
}

#[test]
fn validate_unknown_variable_span() {
    let t = "a-${NOPE}-b";
    assert_eq!(
        issues(t, &two()),
        vec![issue(
            TemplateIssueKind::UnknownVariable("NOPE".into()),
            2..9
        )]
    );
    let t = "$(Zed)${EXT}";
    assert_eq!(
        issues(t, &two()),
        vec![issue(
            TemplateIssueKind::UnknownVariable("Zed".into()),
            0..6
        )]
    );
}

#[test]
fn validate_unterminated_span() {
    let t = "${FILENAME}-${EXT";
    assert_eq!(
        issues(t, &two()),
        vec![issue(TemplateIssueKind::Unterminated, 12..17)]
    );
}

#[test]
fn validate_empty_span() {
    let t = "${SEG_SUFFIX}";
    let r = issues(t, &[seg(0, 1000, 1, 1, "")]);
    assert_eq!(r, vec![issue(TemplateIssueKind::Empty, 0..t.len())]);
    assert_eq!(
        issues("", &two()),
        vec![issue(TemplateIssueKind::Empty, 0..0)]
    );
}

#[test]
fn validate_duplicate_names_span() {
    let t = "${FILENAME}${EXT}";
    assert_eq!(
        issues(t, &two()),
        vec![issue(TemplateIssueKind::DuplicateNames, 0..t.len())]
    );
}

#[test]
fn validate_same_as_source_span() {
    let t = "${FILENAME}${EXT}";
    assert_eq!(
        issues(t, &[seg(0, 1000, 1, 1, "")]),
        vec![issue(TemplateIssueKind::SameAsSource, 0..t.len())]
    );
}

#[test]
fn validate_returns_all_issues() {
    let t = "${A}-${B}-${EXT";
    let r = issues(t, &two());
    assert_eq!(
        kinds(&r),
        vec![
            TemplateIssueKind::UnknownVariable("A".into()),
            TemplateIssueKind::UnknownVariable("B".into()),
            TemplateIssueKind::Unterminated
        ]
    );
    assert_eq!(r[0].span, 0..4);
    assert_eq!(r[1].span, 5..9);
    assert_eq!(r[2].span, 10..15);
}

fn kinds(v: &[TemplateIssue]) -> Vec<TemplateIssueKind> {
    v.iter().map(|i| i.kind.clone()).collect()
}

#[test]
fn duplicate_names_are_an_error() {
    let e = names_for("${FILENAME}${EXT}", "src.mkv", ".mp4", &two()).unwrap_err();
    assert_eq!(
        e,
        NamesError::DuplicateNames {
            names: vec!["src.mp4".into(), "src.mp4".into()]
        }
    );
}

#[test]
fn duplicates_are_case_insensitive() {
    let segs = vec![seg(0, 1, 1, 2, "A"), seg(2, 3, 2, 2, "a")];
    let e = names_for("${SEG_LABEL}${EXT}", "m.mp4", ".mp4", &segs).unwrap_err();
    assert!(matches!(e, NamesError::DuplicateNames { .. }));
    assert_eq!(
        issues("${SEG_LABEL}${EXT}", &segs)
            .iter()
            .map(|i| i.kind.clone())
            .collect::<Vec<_>>(),
        vec![TemplateIssueKind::DuplicateNames]
    );
}

#[test]
fn same_as_source_rejected() {
    let e = names_for(
        "${FILENAME}${EXT}",
        "/d/movie.mp4",
        ".mp4",
        &[seg(0, 1000, 1, 1, "")],
    )
    .unwrap_err();
    assert_eq!(e, NamesError::SameAsSource);
}

#[test]
fn same_as_source_is_case_insensitive() {
    let e = names_for(
        "Movie${EXT}",
        "/d/movie.mp4",
        ".mp4",
        &[seg(0, 1000, 1, 1, "")],
    )
    .unwrap_err();
    assert_eq!(e, NamesError::SameAsSource);
}

#[test]
fn counters_are_inputs_and_constant_across_segments() {
    let c = ExportCounters {
        export_count: 7,
        file_export_count: 4,
    };
    let r = generate_cut_names(
        "${EXPORT_COUNT}-${FILE_EXPORT_COUNT}-${SEG_NUM_INT}${EXT}",
        Path::new("m.mkv"),
        ".mp4",
        &two(),
        0,
        c,
        &FsProfile::strictest(),
    )
    .unwrap();
    assert_eq!(r.names, vec!["7-4-1.mp4", "7-4-2.mp4"]);
}

#[test]
fn problems_have_no_duplicates() {
    let segs = vec![seg(0, 1, 1, 2, "a:b"), seg(2, 3, 2, 2, "c:d")];
    let r = names_for("${SEG_LABEL}${EXT}", "m.mp4", ".mp4", &segs).unwrap();
    assert_eq!(r.problems, vec![NameProblem::InvalidCharsReplaced]);
}

#[test]
fn sanitise_replaces_invalid() {
    assert_eq!(san("a:b/c"), "a_b_c");
    assert_eq!(san("a\\b*c?d\"e<f>g|h"), "a_b_c_d_e_f_g_h");
    assert_eq!(san("a\u{1}b\tc"), "a_b_c");
    assert_eq!(san("name. . "), "name");
}

#[test]
fn sanitise_never_empty_for_non_empty_input() {
    assert_eq!(san("..."), "_");
    assert_eq!(san(" "), "_");
    assert_eq!(san(""), "");
}

#[test]
fn reserved_prefix_not_applied_inside_seg_suffix() {
    let c = ctx(Some(seg(0, 1000, 1, 2, "con")));
    assert_eq!(render("${SEG_SUFFIX}", &c).unwrap(), "-con");
}

fn jp(n: usize) -> String {
    "導".repeat(n)
}

#[test]
fn truncate_keeps_extension_and_char_boundary() {
    let name = format!("{}.mp4", jp(300));
    let apfs = truncate_keep_ext(&name, &FsProfile::apfs(true));
    let ntfs = truncate_keep_ext(&name, &FsProfile::ntfs());
    assert!(apfs.len() <= 255, "{}", apfs.len());
    assert!(ntfs.encode_utf16().count() <= 255);
    assert!(apfs.ends_with(".mp4") && ntfs.ends_with(".mp4"));
    assert!(ntfs.chars().count() > apfs.chars().count());
    assert_eq!(apfs.chars().count(), 83 + 4);
    assert_eq!(ntfs.chars().count(), 255);
}

#[test]
fn ext4_japanese_fits_bytes() {
    let name = format!("{}.mp4", jp(300));
    let t = truncate_keep_ext(&name, &FsProfile::ext4(false));
    assert!(t.len() <= 255);
    assert!(t.ends_with(".mp4"));
}

#[test]
fn strictest_satisfies_both_limits() {
    let fs = FsProfile::strictest();
    let t = truncate_keep_ext(&format!("{}.mp4", jp(300)), &fs);
    assert!(t.len() <= 255 && t.encode_utf16().count() <= 255);
    assert!(fs.fits_name(&t));
}

#[test]
fn emoji_counts_by_unit() {
    let e = "\u{1F600}";
    assert_eq!(e.encode_utf16().count(), 2);
    let name = format!("{}.mp4", e.repeat(200));
    let ntfs = truncate_keep_ext(&name, &FsProfile::ntfs());
    let apfs = truncate_keep_ext(&name, &FsProfile::apfs(true));
    assert_eq!(ntfs.matches(e).count(), 125);
    assert_eq!(ntfs.encode_utf16().count(), 254);
    assert_eq!(apfs.matches(e).count(), 62);
    assert_eq!(apfs.len(), 252);
}

#[test]
fn truncate_keeps_one_stem_char_when_ext_fills_budget() {
    let name = format!("{}.{}", "a".repeat(300), "x".repeat(9));
    let t = truncate_keep_ext(&name, &FsProfile::ntfs());
    assert!(t.len() <= 255 && t.ends_with(".xxxxxxxxx"));
    assert!(t.starts_with('a'));
}

#[test]
fn truncate_short_name_unchanged() {
    assert_eq!(truncate_keep_ext("a.mp4", &FsProfile::strictest()), "a.mp4");
}

#[test]
fn too_long_name_reports_truncation() {
    let r = names_fs(
        "${SEG_LABEL}${EXT}",
        "m.mp4",
        ".mp4",
        &[seg(0, 1000, 1, 1, &jp(300))],
        &FsProfile::apfs(true),
    )
    .unwrap();
    assert!(r.names[0].len() <= 255);
    assert!(r.problems.contains(&NameProblem::TooLongTruncated));
}

#[test]
fn case_collisions_by_profile() {
    let segs = vec![seg(0, 1, 1, 2, "A"), seg(2, 3, 2, 2, "a")];
    let t = "${SEG_LABEL}${EXT}";
    for fs in [
        FsProfile::apfs(true),
        FsProfile::ntfs(),
        FsProfile::exfat(),
        FsProfile::fat32(),
        FsProfile::ext4(false).for_host(HostOs::MacOs),
    ] {
        let r = names_fs(t, "m.mkv", ".mp4", &segs, &fs);
        if fs.kind == FsKind::Ext4 {
            assert!(r.is_ok());
        } else {
            assert!(
                matches!(r, Err(NamesError::DuplicateNames { .. })),
                "{:?}",
                fs.kind
            );
        }
    }
    assert!(names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::apfs(false)).is_ok());
    assert!(names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::ext4(false)).is_ok());
}

#[test]
fn normalisation_collisions_by_profile() {
    let segs = vec![seg(0, 1, 1, 2, "\u{e9}"), seg(2, 3, 2, 2, "e\u{301}")];
    let t = "${SEG_LABEL}${EXT}";
    assert!(matches!(
        names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::apfs(true)),
        Err(NamesError::DuplicateNames { .. })
    ));
    assert!(names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::ntfs()).is_ok());
    assert!(names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::ext4(false)).is_ok());
}

#[test]
fn reserved_and_forbidden_by_profile() {
    assert_eq!(sanitise("con", &FsProfile::ntfs()), "_con");
    assert_eq!(sanitise("NUL.txt", &FsProfile::ntfs()), "_NUL.txt");
    assert_eq!(sanitise("LPT9.mp4", &FsProfile::fat32()), "_LPT9.mp4");
    assert_eq!(sanitise("console", &FsProfile::ntfs()), "console");
    assert_eq!(sanitise("con", &FsProfile::apfs(true)), "con");
    assert_eq!(sanitise("a:b", &FsProfile::apfs(true)), "a_b");
    assert_eq!(sanitise("a\\b", &FsProfile::apfs(true)), "a\\b");
    assert_eq!(sanitise("a:b", &FsProfile::ext4(false)), "a:b");
    assert_eq!(
        sanitise("a:b", &FsProfile::ext4(false).for_host(HostOs::MacOs)),
        "a_b"
    );
    assert_eq!(sanitise("con", &FsProfile::ext4(false)), "con");
    assert_eq!(
        sanitise("con", &FsProfile::ext4(false).for_host(HostOs::Windows)),
        "_con"
    );
    assert_eq!(sanitise("x. ", &FsProfile::ext4(false)), "x. ");
}

#[test]
fn host_keeps_volume_case_rules() {
    assert!(
        !FsProfile::ext4(false)
            .for_host(HostOs::Windows)
            .case_insensitive
    );
    assert!(FsProfile::ext4(true).case_insensitive);
}

#[test]
fn same_as_source_case_insensitive_profile() {
    let one = [seg(0, 1000, 1, 1, "")];
    let e = names_fs(
        "Movie${EXT}",
        "/d/movie.mp4",
        ".mp4",
        &one,
        &FsProfile::apfs(true),
    )
    .unwrap_err();
    assert_eq!(e, NamesError::SameAsSource);
    assert!(
        names_fs(
            "Movie${EXT}",
            "/d/movie.mp4",
            ".mp4",
            &one,
            &FsProfile::ext4(false)
        )
        .is_ok()
    );
}

#[test]
fn file_size_limits() {
    assert_eq!(FsProfile::fat32().check_file_size(4_294_967_295), Ok(()));
    assert_eq!(
        FsProfile::fat32().check_file_size(4_294_967_296),
        Err(FileSizeProblem::TooLarge {
            limit: 4_294_967_295,
            actual: 4_294_967_296
        })
    );
    assert_eq!(FsProfile::ntfs().check_file_size(u64::MAX), Ok(()));
    assert_eq!(FsProfile::strictest().max_file_size, None);
    assert_eq!(
        FsProfile::strictest().check_file_size(10 * 1024 * 1024 * 1024),
        Ok(())
    );
}

#[test]
fn path_length_limits() {
    let dir = format!("/{}", "a".repeat(250));
    let name = "b".repeat(20);
    assert_eq!(
        FsProfile::ntfs().check_path_len(Path::new(&dir), &name, false),
        Err(PathProblem::TooLong {
            unit: LengthUnit::Utf16Units,
            limit: 260,
            actual: 1 + 250 + 1 + 20
        })
    );
    assert_eq!(
        FsProfile::ntfs().check_path_len(Path::new(&dir), &name, true),
        Ok(())
    );
    assert_eq!(
        FsProfile::apfs(true).check_path_len(Path::new(&dir), &name, false),
        Ok(())
    );
    let long = format!("/{}", "a".repeat(1100));
    assert!(matches!(
        FsProfile::apfs(true).check_path_len(Path::new(&long), "x", true),
        Err(PathProblem::TooLong {
            unit: LengthUnit::Utf8Bytes,
            limit: 1024,
            ..
        })
    ));
}

#[test]
fn truncation_cannot_leave_trailing_space_or_dot() {
    let label = format!("{} bcd", "a".repeat(254));
    let r = names_for("${SEG_LABEL}", "m.mp4", "", &[seg(0, 1, 1, 1, &label)]).unwrap();
    assert_eq!(r.names[0], "a".repeat(254));
}

#[test]
fn japanese_and_polish_labels_pass_through() {
    let r = names_for(
        DEFAULT_CUT_TEMPLATE,
        "m.mp4",
        ".mp4",
        &[seg(0, 1000, 1, 2, "導入"), seg(1000, 2000, 2, 2, "Wstęp")],
    )
    .unwrap();
    assert!(r.names[0].ends_with("-導入.mp4"));
    assert!(r.names[1].ends_with("-Wstęp.mp4"));
    let combining = "e\u{301}";
    assert_eq!(san(combining), combining);
}

#[test]
fn seg_suffix_numbering_and_label_sanitising() {
    let c = ctx(Some(seg(0, 1000, 3, 12, "")));
    assert_eq!(render("${SEG_SUFFIX}", &c).unwrap(), "-seg03");
    let c = ctx(Some(seg(0, 1000, 3, 120, "")));
    assert_eq!(
        render("${SEG_SUFFIX}|${SEG_NUM}", &c).unwrap(),
        "-seg003|003"
    );
    let c = ctx(Some(seg(0, 1000, 3, 12, "a/b")));
    assert_eq!(
        render("${SEG_SUFFIX}|${SEG_LABEL}", &c).unwrap(),
        "-a_b|a/b"
    );
}

#[test]
fn ext_includes_dot() {
    assert_eq!(render("x${EXT}", &ctx(None)).unwrap(), "x.mp4");
}

#[test]
fn other_variables() {
    let mut s = seg(1500, 4000, 2, 5, "");
    s.selected_number = 1;
    let c = ctx(Some(s));
    assert_eq!(
        render(
            "${SEG_NUM_INT}-${SELECTED_SEG_NUM}-${SELECTED_SEG_NUM_INT}-${CUT_DURATION}-${EPOCH_MS}-${EXPORT_COUNT}-${FILE_EXPORT_COUNT}",
            &c
        )
        .unwrap(),
        "2-01-1-00.00.02.500-1700000123456-3-2"
    );
}

fn pl(n: usize) -> String {
    "\u{105}".repeat(n)
}

// 83 = 251 bytes / 3: each decomposed ą is 3 bytes, and the byte limit is measured on the NFD form.
#[test]
fn hfs_plus_measures_the_decomposed_form() {
    let fs = FsProfile::hfs_plus(true);
    let name = format!("{}.mp4", pl(130));
    assert!(!fs.fits_name(&name));
    let t = truncate_keep_ext(&name, &fs);
    assert!(fs.fits_name(&t));
    assert!(t.ends_with(".mp4"));
    assert!(t.chars().count() < 130 + 4);
    assert!(fs.name_key(&t).encode_utf16().count() <= 255);
    assert_eq!(t.matches('\u{105}').count(), (255 - 4) / 3);
}

#[test]
fn hfs_plus_rules() {
    assert_eq!(sanitise("a:b", &FsProfile::hfs_plus(false)), "a_b");
    assert_eq!(sanitise("con", &FsProfile::hfs_plus(false)), "con");
    let segs = vec![seg(0, 1, 1, 2, "A"), seg(2, 3, 2, 2, "a")];
    let t = "${SEG_LABEL}${EXT}";
    assert!(matches!(
        names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::hfs_plus(false)),
        Err(NamesError::DuplicateNames { .. })
    ));
    assert!(names_fs(t, "m.mkv", ".mp4", &segs, &FsProfile::hfs_plus(true)).is_ok());
}

#[test]
fn normalisation_keys_by_profile() {
    let (nfc, nfd) = ("\u{e9}", "e\u{301}");
    for fs in [
        FsProfile::hfs_plus(false),
        FsProfile::apfs(true),
        FsProfile::zfs(ZfsCase::Sensitive, Some(NormForm::Nfc), HostOs::Linux),
    ] {
        assert_eq!(fs.name_key(nfc), fs.name_key(nfd), "{:?}", fs.kind);
    }
    for fs in [
        FsProfile::ext4(false),
        FsProfile::ntfs(),
        FsProfile::zfs(ZfsCase::Sensitive, None, HostOs::Linux),
    ] {
        assert_ne!(fs.name_key(nfc), fs.name_key(nfd), "{:?}", fs.kind);
    }
}

#[test]
fn zfs_case_modes() {
    let sens = FsProfile::zfs(ZfsCase::Sensitive, None, HostOs::Linux);
    let mixed = FsProfile::zfs(ZfsCase::Mixed, None, HostOs::Linux);
    let insens = FsProfile::zfs(ZfsCase::Insensitive, Some(NormForm::Nfc), HostOs::MacOs);
    assert_ne!(sens.name_key("A"), sens.name_key("a"));
    assert_eq!(mixed.name_key("A"), mixed.name_key("a"));
    assert_eq!(insens.name_key("\u{c9}"), insens.name_key("e\u{301}"));
    assert_eq!(sens.max_path, Some((LengthUnit::Utf8Bytes, 4096)));
    assert_eq!(insens.max_path, Some((LengthUnit::Utf8Bytes, 1024)));
    assert_eq!(sens.max_file_size, None);
}

#[test]
fn zfs_japanese_fits_bytes() {
    let fs = FsProfile::zfs(ZfsCase::Sensitive, None, HostOs::Linux);
    let t = truncate_keep_ext(&format!("{}.mp4", jp(300)), &fs);
    assert!(t.len() <= 255 && t.ends_with(".mp4"));
}

#[test]
fn strictest_satisfies_hfs_plus_measure() {
    let fs = FsProfile::strictest();
    let t = truncate_keep_ext(&format!("{}.mp4", pl(300)), &fs);
    assert!(FsProfile::hfs_plus(true).fits_name(&t));
    assert!(fs.fits_name(&t));
    assert_eq!(fs.max_file_size, None);
}

fn a(n: usize) -> String {
    "a".repeat(n)
}

#[test]
fn exact_name_boundaries() {
    for fs in [FsProfile::apfs(true), FsProfile::ext4(false)] {
        assert!(fs.fits_name(&a(255)), "{:?}", fs.kind);
        assert!(!fs.fits_name(&a(256)), "{:?}", fs.kind);
    }
    let zfs = FsProfile::zfs(ZfsCase::Sensitive, None, HostOs::Linux);
    assert!(zfs.fits_name(&a(255)) && !zfs.fits_name(&a(256)));
    let e = "\u{1F600}";
    for fs in [FsProfile::ntfs(), FsProfile::exfat(), FsProfile::fat32()] {
        assert!(fs.fits_name(&a(255)) && !fs.fits_name(&a(256)));
        assert!(fs.fits_name(&format!("{}{e}", a(253))));
        assert!(!fs.fits_name(&format!("{}{e}", a(254))));
    }
    let hfs = FsProfile::hfs_plus(true);
    assert!(hfs.fits_name(&a(255)) && !hfs.fits_name(&a(256)));
    assert!(hfs.fits_name(&"\u{105}".repeat(85)));
    assert!(!hfs.fits_name(&"\u{105}".repeat(86)));
    let nfd = "a\u{328}".repeat(85);
    assert!(hfs.fits_name(&nfd));
}

#[test]
fn exact_path_boundaries() {
    let name = a(20);
    let dir = |len: usize| format!("/{}", a(len - 1));
    let ntfs = FsProfile::ntfs();
    assert_eq!(
        ntfs.check_path_len(Path::new(&dir(239)), &name, false),
        Ok(())
    );
    assert_eq!(
        ntfs.check_path_len(Path::new(&dir(240)), &name, false),
        Err(PathProblem::TooLong {
            unit: LengthUnit::Utf16Units,
            limit: 260,
            actual: 261
        })
    );
    let apfs = FsProfile::apfs(true);
    assert_eq!(
        apfs.check_path_len(Path::new(&dir(1003)), &name, false),
        Ok(())
    );
    assert_eq!(
        apfs.check_path_len(Path::new(&dir(1004)), &name, false),
        Err(PathProblem::TooLong {
            unit: LengthUnit::Utf8Bytes,
            limit: 1024,
            actual: 1025
        })
    );
}

type Case = (
    FsProfile,
    Vec<(LengthUnit, usize)>,
    Option<(LengthUnit, usize)>,
);

#[test]
fn profile_constants_table() {
    use LengthUnit::*;
    let win_forbidden = "\\/:*?\"<>|";
    let cases: Vec<Case> = vec![
        (
            FsProfile::apfs(true),
            vec![(Utf8Bytes, 255)],
            Some((Utf8Bytes, 1024)),
        ),
        (
            FsProfile::ext4(false),
            vec![(Utf8Bytes, 255)],
            Some((Utf8Bytes, 4096)),
        ),
        (
            FsProfile::ntfs(),
            vec![(Utf16Units, 255)],
            Some((Utf16Units, 260)),
        ),
        (
            FsProfile::exfat(),
            vec![(Utf16Units, 255)],
            Some((Utf16Units, 260)),
        ),
        (
            FsProfile::fat32(),
            vec![(Utf16Units, 255)],
            Some((Utf16Units, 260)),
        ),
        (
            FsProfile::hfs_plus(true),
            vec![(Utf16Units, 255), (Utf8Bytes, 255)],
            Some((Utf8Bytes, 1024)),
        ),
        (
            FsProfile::zfs(ZfsCase::Sensitive, None, HostOs::Linux),
            vec![(Utf8Bytes, 255)],
            Some((Utf8Bytes, 4096)),
        ),
    ];
    for (fs, limits, path) in cases {
        assert_eq!(fs.limits, limits, "{:?}", fs.kind);
        assert_eq!(fs.max_path, path, "{:?}", fs.kind);
        assert!(fs.forbidden.contains(&'/') && fs.forbidden.contains(&'\0'));
        let windows_like = matches!(fs.kind, FsKind::Ntfs | FsKind::ExFat | FsKind::Fat32);
        for c in win_forbidden.chars().filter(|c| *c != '/' && *c != ':') {
            assert_eq!(fs.forbidden.contains(&c), windows_like, "{:?} {c}", fs.kind);
        }
        let colon = windows_like || matches!(fs.kind, FsKind::Apfs | FsKind::HfsPlus);
        assert_eq!(fs.forbidden.contains(&':'), colon, "{:?}", fs.kind);
        assert_eq!(
            fs.forbidden.contains(&'\u{1f}'),
            windows_like,
            "{:?}",
            fs.kind
        );
    }
}

#[test]
fn name_key_is_normalised_after_case_folding() {
    let fs = FsProfile::apfs(true);
    assert_eq!(fs.name_key("\u{130}"), "i\u{307}");
    for s in ["\u{130}", "\u{130}\u{323}", "\u{1e9e}\u{301}", "\u{3a3}"] {
        let k = fs.name_key(s);
        assert_eq!(fs.name_key(&k), k, "{s:?}");
    }
}

#[test]
fn span_indexes_original_template_after_non_ascii() {
    let t = "導入-${x}";
    let r = issues(t, &two());
    assert_eq!(r.len(), 1);
    assert_eq!(&t[r[0].span.clone()], "${x}");
    assert_eq!(r[0].span, 7..11);
}

#[test]
fn source_without_a_name_is_an_error() {
    let e = names_fs(
        "${FILENAME}${EXT}",
        "/",
        ".mp4",
        &two(),
        &FsProfile::strictest(),
    )
    .unwrap_err();
    assert_eq!(e, NamesError::SourceHasNoName);
}

#[test]
fn smb_profile() {
    let smb = FsProfile::smb();
    assert_eq!(smb.kind, FsKind::Smb);
    assert_eq!(sanitise("a:b", &smb), "a_b");
    assert_eq!(sanitise("CON", &smb), "_CON");
    let t = truncate_keep_ext(&format!("{}.mp4", jp(300)), &smb);
    assert!(t.encode_utf16().count() <= 255 && t.ends_with(".mp4"));
    assert_eq!(smb.check_file_size(10 * 1024 * 1024 * 1024), Ok(()));
    assert_eq!(smb.normalization, None);
    assert!(smb.case_insensitive);
    let mac = FsProfile::smb().for_host(HostOs::MacOs);
    assert_eq!(mac.max_path, Some((LengthUnit::Utf8Bytes, 1024)));
    assert_eq!(
        FsProfile::smb().for_host(HostOs::Linux).max_path,
        Some((LengthUnit::Utf8Bytes, 4096))
    );
    assert_eq!(
        FsProfile::smb().for_host(HostOs::Windows).max_path,
        Some((LengthUnit::Utf16Units, 260))
    );
}

#[test]
fn nfs_profile() {
    let nfs = FsProfile::nfs(Some(143), false);
    assert_eq!(nfs.kind, FsKind::Nfs);
    let t = truncate_keep_ext(&format!("{}.mp4", a(300)), &nfs);
    assert_eq!(t.len(), 143);
    assert_ne!(nfs.name_key("A"), nfs.name_key("a"));
    assert_eq!(
        FsProfile::nfs(Some(300), false).limits,
        vec![(LengthUnit::Utf8Bytes, 255)]
    );
    assert!(FsProfile::nfs(Some(143), true).case_insensitive);
    assert_eq!(nfs.check_file_size(u64::MAX), Ok(()));
    assert_eq!(
        FsProfile::nfs(Some(143), false)
            .for_host(HostOs::Linux)
            .max_path,
        Some((LengthUnit::Utf8Bytes, 4096))
    );
    let un = FsProfile::nfs(None, false);
    let st = FsProfile::strictest();
    assert_eq!(un.limits, st.limits);
    assert_eq!(un.forbidden, st.forbidden);
    assert_eq!(un.case_insensitive, st.case_insensitive);
    assert_eq!(un.reserved_device_names, st.reserved_device_names);
    assert_eq!(un.max_file_size, None);
}

#[test]
fn path_problem_reports_the_unit_of_its_limit() {
    let dir = format!("/{}", "a".repeat(5000));
    let unit_of = |fs: FsProfile| match fs.check_path_len(Path::new(&dir), "x", false) {
        Err(PathProblem::TooLong { unit, .. }) => unit,
        other => panic!("expected TooLong, got {other:?}"),
    };
    for fs in [
        FsProfile::ntfs(),
        FsProfile::exfat(),
        FsProfile::fat32(),
        FsProfile::smb(),
        FsProfile::smb().for_host(HostOs::Windows),
    ] {
        assert_eq!(unit_of(fs), LengthUnit::Utf16Units);
    }
    for fs in [FsProfile::apfs(true), FsProfile::ext4(false)] {
        assert_eq!(unit_of(fs), LengthUnit::Utf8Bytes);
    }
}
