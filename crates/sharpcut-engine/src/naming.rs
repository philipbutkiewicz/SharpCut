use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;

use crate::fs_profile::FsProfile;
use sharpcut_media::{Rational, Timestamp};

pub const DEFAULT_CUT_TEMPLATE: &str = "${FILENAME}-${CUT_FROM}-${CUT_TO}${SEG_SUFFIX}${EXT}";
pub const DEFAULT_CUT_MERGED_TEMPLATE: &str = "${FILENAME}-cut-merged-${EPOCH_MS}${EXT}";
pub const DEFAULT_MERGED_TEMPLATE: &str = "${FILENAME}-merged-${EPOCH_MS}${EXT}";
pub const DEFAULT_TRANSCODE_TEMPLATE: &str = "${FILENAME}-transcoded${EXT}";
pub const DEFAULT_ROTATE_TEMPLATE: &str = "${FILENAME}-rotated${EXT}";
pub const DEFAULT_CROP_TEMPLATE: &str = "${FILENAME}-cropped${EXT}";
pub const DEFAULT_RESIZE_TEMPLATE: &str = "${FILENAME}-resized${EXT}";

const MAX_EXT_CHARS: usize = 10;

#[derive(Clone, Debug)]
pub struct SegNameInfo {
    pub from: Timestamp,
    pub to: Timestamp,
    pub number: usize,
    pub total: usize,
    pub selected_number: usize,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportCounters {
    pub export_count: u32,
    pub file_export_count: u32,
}

#[derive(Clone, Debug)]
pub struct NameContext {
    pub filename: String,
    /// Includes the dot, unlike v1's `$(Ext)`.
    pub ext: String,
    pub seg: Option<SegNameInfo>,
    pub epoch_ms: u64,
    pub counters: ExportCounters,
    pub fs: FsProfile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateIssueKind {
    UnknownVariable(String),
    Unterminated,
    Empty,
    DuplicateNames,
    SameAsSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateIssue {
    pub kind: TemplateIssueKind,
    /// Byte offsets into the template, not char offsets.
    pub span: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NamesError {
    Template(TemplateIssue),
    DuplicateNames { names: Vec<String> },
    SameAsSource,
    SourceHasNoName,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameProblem {
    TooLongTruncated,
    InvalidCharsReplaced,
}

#[derive(Clone, Debug)]
pub struct NamesResult {
    pub names: Vec<String>,
    pub problems: Vec<NameProblem>,
}

fn pad_width(total: usize) -> usize {
    total.max(1).to_string().len().max(2)
}

fn duration(from: Timestamp, to: Timestamp) -> Timestamp {
    let tb = Rational::new(1, 1_000_000);
    Timestamp::new(to.rescale(tb).pts - from.rescale(tb).pts, tb)
}

#[derive(Clone, Copy)]
enum Var {
    Filename,
    Ext,
    ExtNoDot,
    CutFrom,
    CutTo,
    CutDuration,
    SegNum,
    SegNumInt,
    SelectedSegNum,
    SelectedSegNumInt,
    SegLabel,
    SegSuffix,
    EpochMs,
    EpochSecs,
    ExportCount,
    FileExportCount,
}

fn parse_var(name: &str, alias: bool) -> Option<Var> {
    Some(match (alias, name) {
        (false, "FILENAME") | (true, "OriginalFn") => Var::Filename,
        (false, "EXT") => Var::Ext,
        (true, "Ext") => Var::ExtNoDot,
        (false, "CUT_FROM") | (true, "SegStart") => Var::CutFrom,
        (false, "CUT_TO") | (true, "SegEnd") => Var::CutTo,
        (false, "CUT_DURATION") => Var::CutDuration,
        (false, "SEG_NUM") => Var::SegNum,
        (false, "SEG_NUM_INT") => Var::SegNumInt,
        (false, "SELECTED_SEG_NUM") => Var::SelectedSegNum,
        (false, "SELECTED_SEG_NUM_INT") => Var::SelectedSegNumInt,
        (false, "SEG_LABEL") => Var::SegLabel,
        (false, "SEG_SUFFIX") => Var::SegSuffix,
        (false, "EPOCH_MS") => Var::EpochMs,
        (true, "Timestamp") => Var::EpochSecs,
        (false, "EXPORT_COUNT") => Var::ExportCount,
        (false, "FILE_EXPORT_COUNT") => Var::FileExportCount,
        _ => return None,
    })
}

/// Segment variables are empty when there is no segment (merge templates).
fn eval(var: Var, ctx: &NameContext) -> String {
    let seg = ctx.seg.as_ref();
    let width = seg.map_or(2, |s| pad_width(s.total));
    match var {
        Var::Filename => ctx.filename.clone(),
        Var::Ext => ctx.ext.clone(),
        // v1 templates wrote the dot themselves.
        Var::ExtNoDot => ctx.ext.strip_prefix('.').unwrap_or(&ctx.ext).to_string(),
        Var::CutFrom => seg.map_or(String::new(), |s| s.from.file_name_friendly()),
        Var::CutTo => seg.map_or(String::new(), |s| s.to.file_name_friendly()),
        Var::CutDuration => seg.map_or(String::new(), |s| {
            duration(s.from, s.to).file_name_friendly()
        }),
        Var::SegNum => seg.map_or(String::new(), |s| format!("{:0width$}", s.number)),
        Var::SegNumInt => seg.map_or(String::new(), |s| s.number.to_string()),
        Var::SelectedSegNum => {
            seg.map_or(String::new(), |s| format!("{:0width$}", s.selected_number))
        }
        Var::SelectedSegNumInt => seg.map_or(String::new(), |s| s.selected_number.to_string()),
        Var::SegLabel => seg.map_or(String::new(), |s| s.label.clone()),
        Var::SegSuffix => match seg {
            Some(s) if !s.label.is_empty() => {
                format!("-{}", sanitise_chars(&s.label, &ctx.fs))
            }
            Some(s) if s.total > 1 => format!("-seg{:0width$}", s.number),
            _ => String::new(),
        },
        Var::EpochMs => ctx.epoch_ms.to_string(),
        Var::EpochSecs => (ctx.epoch_ms / 1000).to_string(),
        Var::ExportCount => ctx.counters.export_count.to_string(),
        Var::FileExportCount => ctx.counters.file_export_count.to_string(),
    }
}

enum Token<'a> {
    Literal(&'a str),
    Var(Var),
}

fn scan(template: &str) -> (Vec<Token<'_>>, Vec<TemplateIssue>) {
    let mut tokens = Vec::new();
    let mut issues = Vec::new();
    let mut pos = 0;
    while let Some(off) = template[pos..].find('$') {
        let i = pos + off;
        let after = &template[i + 1..];
        let (close, alias) = match after.chars().next() {
            Some('{') => ('}', false),
            Some('(') => (')', true),
            _ => {
                tokens.push(Token::Literal(&template[pos..i + 1]));
                pos = i + 1;
                continue;
            }
        };
        tokens.push(Token::Literal(&template[pos..i]));
        let body_start = i + 2;
        let Some(len) = template[body_start..].find(close) else {
            issues.push(TemplateIssue {
                kind: TemplateIssueKind::Unterminated,
                span: i..template.len(),
            });
            pos = template.len();
            break;
        };
        let name = &template[body_start..body_start + len];
        let end = body_start + len + 1;
        match parse_var(name, alias) {
            Some(v) => tokens.push(Token::Var(v)),
            None => issues.push(TemplateIssue {
                kind: TemplateIssueKind::UnknownVariable(name.to_string()),
                span: i..end,
            }),
        }
        pos = end;
    }
    tokens.push(Token::Literal(&template[pos..]));
    (tokens, issues)
}

fn render_tokens(tokens: &[Token<'_>], ctx: &NameContext) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Literal(l) => out.push_str(l),
            Token::Var(v) => out.push_str(&eval(*v, ctx)),
        }
    }
    out
}

pub fn render(template: &str, ctx: &NameContext) -> Result<String, TemplateIssue> {
    let (tokens, mut issues) = scan(template);
    if !issues.is_empty() {
        return Err(issues.swap_remove(0));
    }
    let out = render_tokens(&tokens, ctx);
    if out.is_empty() {
        return Err(TemplateIssue {
            kind: TemplateIssueKind::Empty,
            span: 0..template.len(),
        });
    }
    Ok(out)
}

/// Does not apply the reserved-name prefix, which belongs to whole names only.
fn sanitise_chars(name: &str, fs: &FsProfile) -> String {
    if name.is_empty() {
        return String::new();
    }
    let replaced: String = name
        .chars()
        .map(|c| if fs.forbidden.contains(&c) { '_' } else { c })
        .collect();
    let trimmed = if fs.trim_trailing_dot_space {
        replaced.trim_end_matches(['.', ' '])
    } else {
        replaced.as_str()
    };
    if trimmed.is_empty() {
        "_".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn sanitise(name: &str, fs: &FsProfile) -> String {
    let mut out = sanitise_chars(name, fs);
    if fs.reserved_device_names && is_reserved_windows_name(&out) {
        out.insert(0, '_');
    }
    out
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let up = stem.to_ascii_uppercase();
    matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (up.len() == 4
            && (up.starts_with("COM") || up.starts_with("LPT"))
            && matches!(up.as_bytes()[3], b'1'..=b'9'))
}

/// Dotfiles and tails longer than 10 characters count as no extension, so a
/// long name with a stray dot is cut like any other name.
fn ext_start(name: &str) -> Option<usize> {
    let i = name.rfind('.')?;
    (i > 0 && name[i..].chars().count() <= MAX_EXT_CHARS).then_some(i)
}

/// The extension is kept whole even when it leaves no room, but one stem
/// character always survives.
pub fn truncate_keep_ext(name: &str, fs: &FsProfile) -> String {
    if fs.fits_name(name) {
        return name.to_string();
    }
    let (stem, ext) = name.split_at(ext_start(name).unwrap_or(name.len()));
    let mut out = String::new();
    for (n, c) in stem.chars().enumerate() {
        let before = out.len();
        out.push(c);
        out.push_str(ext);
        let fits = fs.fits_name(&out);
        out.truncate(out.len() - ext.len());
        if n >= 1 && !fits {
            out.truncate(before);
            break;
        }
    }
    out.push_str(ext);
    sanitise(&out, fs)
}

fn push_problem(problems: &mut Vec<NameProblem>, p: NameProblem) {
    if !problems.contains(&p) {
        problems.push(p);
    }
}

fn source_names(path: &Path) -> Option<(String, String)> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some((stem, name))
}

fn build_names(
    template: &str,
    source_path: &Path,
    ext: &str,
    segs: &[SegNameInfo],
    epoch_ms: u64,
    counters: ExportCounters,
    fs: &FsProfile,
) -> Result<NamesResult, NamesError> {
    let (tokens, mut issues) = scan(template);
    if !issues.is_empty() {
        return Err(NamesError::Template(issues.swap_remove(0)));
    }
    let (filename, source_name) = source_names(source_path).ok_or(NamesError::SourceHasNoName)?;

    let mut names = Vec::new();
    let mut problems = Vec::new();
    for s in segs {
        let ctx = NameContext {
            filename: filename.clone(),
            ext: ext.to_string(),
            seg: Some(s.clone()),
            epoch_ms,
            counters,
            fs: fs.clone(),
        };
        let raw = render_tokens(&tokens, &ctx);
        if raw.is_empty() {
            return Err(NamesError::Template(TemplateIssue {
                kind: TemplateIssueKind::Empty,
                span: 0..template.len(),
            }));
        }
        let clean = sanitise(&raw, fs);
        if clean != raw {
            push_problem(&mut problems, NameProblem::InvalidCharsReplaced);
        }
        let cut = truncate_keep_ext(&clean, fs);
        if cut != clean {
            push_problem(&mut problems, NameProblem::TooLongTruncated);
        }
        names.push(cut);
    }

    let mut seen = HashSet::new();
    let mut dup_keys = HashSet::new();
    for n in &names {
        let k = fs.name_key(n);
        if !seen.insert(k.clone()) {
            dup_keys.insert(k);
        }
    }
    if !dup_keys.is_empty() {
        let names = names
            .into_iter()
            .filter(|n| dup_keys.contains(&fs.name_key(n)))
            .collect();
        return Err(NamesError::DuplicateNames { names });
    }
    let source_key = fs.name_key(&source_name);
    if names.iter().any(|n| fs.name_key(n) == source_key) {
        return Err(NamesError::SameAsSource);
    }
    Ok(NamesResult { names, problems })
}

/// Also serves as the live preview: take the first and last entries of `names`.
pub fn generate_cut_names(
    template: &str,
    source_path: &Path,
    ext: &str,
    segs: &[SegNameInfo],
    epoch_ms: u64,
    counters: ExportCounters,
    fs: &FsProfile,
) -> Result<NamesResult, NamesError> {
    build_names(template, source_path, ext, segs, epoch_ms, counters, fs)
}

/// Meant to run on every keystroke: one scan plus one render per segment.
pub fn validate_template(
    template: &str,
    segs: &[SegNameInfo],
    source_path: &Path,
    ext: &str,
    fs: &FsProfile,
) -> Vec<TemplateIssue> {
    let (_, issues) = scan(template);
    if !issues.is_empty() {
        return issues;
    }
    let whole = 0..template.len();
    if segs.is_empty() {
        let (tokens, _) = scan(template);
        let Some((filename, _)) = source_names(source_path) else {
            return Vec::new();
        };
        let ctx = NameContext {
            filename,
            ext: ext.to_string(),
            seg: None,
            epoch_ms: 0,
            counters: ExportCounters::default(),
            fs: fs.clone(),
        };
        if render_tokens(&tokens, &ctx).is_empty() {
            return vec![TemplateIssue {
                kind: TemplateIssueKind::Empty,
                span: whole,
            }];
        }
        return Vec::new();
    }
    let kind = match build_names(
        template,
        source_path,
        ext,
        segs,
        0,
        ExportCounters::default(),
        fs,
    ) {
        Ok(_) => return Vec::new(),
        Err(NamesError::Template(i)) => return vec![i],
        Err(NamesError::DuplicateNames { .. }) => TemplateIssueKind::DuplicateNames,
        Err(NamesError::SameAsSource) => TemplateIssueKind::SameAsSource,
        // Not the template's fault, so there is no span to point at.
        Err(NamesError::SourceHasNoName) => return Vec::new(),
    };
    vec![TemplateIssue { kind, span: whole }]
}
