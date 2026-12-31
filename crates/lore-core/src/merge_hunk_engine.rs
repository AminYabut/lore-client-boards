use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

const MAX_CONTEXT_LINES: usize = 3;
const MAX_MYERS_DISTANCE: usize = 2048;
const MAX_HISTOGRAM_OCCURRENCES: usize = 64;
const MAX_INTRALINE_TOKENS: usize = 1500;
const LARGE_HUNK_FILE_THRESHOLD: usize = 50;
const LARGE_HUNK_PERCENT_THRESHOLD: usize = 45;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictSourceMode {
    ThreeWayRevision,
    ThreeWayDiff3Markers,
    TwoWayFallback,
    WorkspaceClean,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ConcatenationWarningReason {
    HeaderGuardOrGeneratedInclude,
    SpansLargePortionOfFile,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineToken {
    pub text: String,
    pub changed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictHunk {
    pub hunk_index: usize,
    pub segment_index: usize,
    pub base_lines: Option<Vec<String>>,
    pub ours_lines: Vec<String>,
    pub theirs_lines: Vec<String>,
    pub ours_tokens: Vec<Vec<InlineToken>>,
    pub theirs_tokens: Vec<Vec<InlineToken>>,
    pub ours_start_line: usize,
    pub ours_end_line: usize,
    pub theirs_start_line: usize,
    pub theirs_end_line: usize,
    pub base_start_line: Option<usize>,
    pub base_end_line: Option<usize>,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
    pub requires_concatenation_override: bool,
    pub concatenation_warning_reason: Option<ConcatenationWarningReason>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MergeSegment {
    Unchanged {
        lines: Vec<String>,
        ours_start_line: usize,
        theirs_start_line: usize,
    },
    AutoMergedOurs {
        lines: Vec<String>,
        base_lines: Vec<String>,
        ours_start_line: usize,
    },
    AutoMergedTheirs {
        lines: Vec<String>,
        base_lines: Vec<String>,
        theirs_start_line: usize,
    },
    AutoMergedIdentical {
        lines: Vec<String>,
        ours_start_line: usize,
        theirs_start_line: usize,
    },
    Conflict {
        hunk_index: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeValidationSeverity {
    Error,
    Warning,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeValidationIssue {
    pub severity: MergeValidationSeverity,
    pub code: String,
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeValidationResult {
    pub valid: bool,
    pub errors: Vec<MergeValidationIssue>,
    pub warnings: Vec<MergeValidationIssue>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeAnalysisResult {
    pub file_path: String,
    pub line_ending: LineEnding,
    pub trailing_newline: bool,
    pub source_mode: ConflictSourceMode,
    pub expected_content: String,
    pub total_lines: usize,
    pub unchanged_line_count: usize,
    pub auto_merged_ours_hunks: usize,
    pub auto_merged_theirs_hunks: usize,
    pub auto_merged_identical_hunks: usize,
    pub has_base: bool,
    pub hunks: Vec<ConflictHunk>,
    pub segments: Vec<MergeSegment>,
    pub initial_validation: MergeValidationResult,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiffOp {
    Equal {
        a_start: usize,
        b_start: usize,
        len: usize,
    },
    Replace {
        a_start: usize,
        a_len: usize,
        b_start: usize,
        b_len: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChangeSpan {
    base_start: usize,
    base_end: usize,
    side_start: usize,
    side_end: usize,
    is_ours: bool,
}

fn count_eol_styles(text: &str) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut bare_lf = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\r' && index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
            crlf += 1;
            index += 2;
        } else if bytes[index] == b'\n' {
            bare_lf += 1;
            index += 1;
        } else {
            index += 1;
        }
    }
    (crlf, bare_lf)
}

pub fn detect_line_ending(primary: &str, fallbacks: &[&str]) -> LineEnding {
    let candidates = std::iter::once(primary).chain(fallbacks.iter().copied());
    for candidate in candidates {
        let (crlf, bare_lf) = count_eol_styles(candidate);
        if crlf > 0 || bare_lf > 0 {
            return if crlf >= bare_lf && crlf > 0 {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            };
        }
    }
    LineEnding::Lf
}

pub fn detect_trailing_newline(primary: &str, fallbacks: &[&str]) -> bool {
    let candidates = std::iter::once(primary).chain(fallbacks.iter().copied());
    for candidate in candidates {
        if !candidate.is_empty() {
            return candidate.ends_with('\n') || candidate.ends_with('\r');
        }
    }
    false
}

pub fn split_normalized_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let stripped = normalized.strip_suffix('\n').unwrap_or(&normalized);
    if stripped.is_empty() && normalized == "\n" {
        return vec![String::new()];
    }
    stripped.split('\n').map(str::to_owned).collect()
}

pub fn reconstruct_text(
    lines: &[String],
    line_ending: LineEnding,
    trailing_newline: bool,
) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let sep = line_ending.as_str();
    let mut out = lines.join(sep);
    if trailing_newline {
        out.push_str(sep);
    }
    out
}

pub fn has_conflict_marker_lines(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("<<<<<<<")
            || trimmed.starts_with(">>>>>>>")
            || trimmed.starts_with("|||||||")
            || trimmed == "======="
            || trimmed.starts_with("======= ")
    })
}

fn push_diff_op(ops: &mut Vec<DiffOp>, op: DiffOp) {
    match (ops.last_mut(), op) {
        (Some(DiffOp::Equal { .. }), DiffOp::Equal { len: 0, .. }) => {}
        (
            Some(DiffOp::Equal {
                a_start,
                b_start,
                len,
            }),
            DiffOp::Equal {
                a_start: next_a,
                b_start: next_b,
                len: next_len,
            },
        ) if *a_start + *len == next_a && *b_start + *len == next_b => {
            *len += next_len;
        }
        (
            Some(DiffOp::Replace {
                a_start,
                a_len,
                b_start,
                b_len,
            }),
            DiffOp::Replace {
                a_start: next_a,
                a_len: next_a_len,
                b_start: next_b,
                b_len: next_b_len,
            },
        ) if *a_start + *a_len == next_a && *b_start + *b_len == next_b => {
            *a_len += next_a_len;
            *b_len += next_b_len;
        }
        (
            _,
            DiffOp::Replace {
                a_len: 0, b_len: 0, ..
            },
        ) => {}
        (_, DiffOp::Equal { len: 0, .. }) => {}
        _ => ops.push(op),
    }
}

fn longest_increasing_pairs(mut pairs: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if pairs.is_empty() {
        return Vec::new();
    }
    pairs.sort_unstable_by_key(|pair| pair.0);
    let mut tails: Vec<usize> = Vec::new();
    let mut tail_indices: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];

    for (idx, &(_, b_pos)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&val| val < b_pos);
        if pos > 0 {
            prev[idx] = Some(tail_indices[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(b_pos);
            tail_indices.push(idx);
        } else {
            tails[pos] = b_pos;
            tail_indices[pos] = idx;
        }
    }

    let mut lis = Vec::with_capacity(tails.len());
    let mut cursor = tail_indices.last().copied();
    while let Some(idx) = cursor {
        lis.push(pairs[idx]);
        cursor = prev[idx];
    }
    lis.reverse();
    lis
}

fn find_patience_anchors<T: Eq + std::hash::Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let mut a_counts: HashMap<&T, (usize, usize)> = HashMap::new();
    for (idx, item) in a.iter().enumerate() {
        let entry = a_counts.entry(item).or_insert((0, idx));
        entry.0 += 1;
    }

    let mut b_counts: HashMap<&T, (usize, usize)> = HashMap::new();
    for (idx, item) in b.iter().enumerate() {
        let entry = b_counts.entry(item).or_insert((0, idx));
        entry.0 += 1;
    }

    let mut unique_pairs = Vec::new();
    for (idx, item) in a.iter().enumerate() {
        if let (Some(&(1, _)), Some(&(1, b_idx))) = (a_counts.get(item), b_counts.get(item)) {
            unique_pairs.push((idx, b_idx));
        }
    }
    longest_increasing_pairs(unique_pairs)
}

fn find_histogram_anchor<T: Eq + std::hash::Hash>(
    a: &[T],
    b: &[T],
) -> Option<(usize, usize, usize)> {
    let mut b_positions: HashMap<&T, Vec<usize>> = HashMap::new();
    for (idx, item) in b.iter().enumerate() {
        let entry = b_positions.entry(item).or_default();
        if entry.len() <= MAX_HISTOGRAM_OCCURRENCES {
            entry.push(idx);
        }
    }

    let mut best_freq = usize::MAX;
    let mut best_len = 0usize;
    let mut best_match: Option<(usize, usize, usize)> = None;

    for (a_idx, item) in a.iter().enumerate() {
        let Some(positions) = b_positions.get(item) else {
            continue;
        };
        if positions.len() > MAX_HISTOGRAM_OCCURRENCES {
            continue;
        }
        let freq = positions.len();
        if freq > best_freq {
            continue;
        }
        for &b_idx in positions {
            let mut start_a = a_idx;
            let mut start_b = b_idx;
            while start_a > 0 && start_b > 0 && a[start_a - 1] == b[start_b - 1] {
                start_a -= 1;
                start_b -= 1;
            }
            let mut end_a = a_idx + 1;
            let mut end_b = b_idx + 1;
            while end_a < a.len() && end_b < b.len() && a[end_a] == b[end_b] {
                end_a += 1;
                end_b += 1;
            }
            let match_len = end_a - start_a;
            if freq < best_freq || (freq == best_freq && match_len > best_len) {
                best_freq = freq;
                best_len = match_len;
                best_match = Some((start_a, start_b, match_len));
            }
        }
    }

    best_match
}

fn myers_diff_slice<T: Eq>(
    a: &[T],
    b: &[T],
    a_offset: usize,
    b_offset: usize,
    max_d: usize,
    ops: &mut Vec<DiffOp>,
) {
    let n = a.len();
    let m = b.len();
    if n == 0 && m == 0 {
        return;
    }
    if n == 0 || m == 0 {
        push_diff_op(
            ops,
            DiffOp::Replace {
                a_start: a_offset,
                a_len: n,
                b_start: b_offset,
                b_len: m,
            },
        );
        return;
    }

    let max = (n + m).min(max_d);
    let offset = max as isize;
    let width = 2 * max + 1;
    let mut v = vec![0isize; width];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found_d: Option<usize> = None;

    'outer: for d in 0..=max {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let k_idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                v[k_idx + 1]
            } else {
                v[k_idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;
            if x as usize >= n && y as usize >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let Some(final_d) = found_d else {
        push_diff_op(
            ops,
            DiffOp::Replace {
                a_start: a_offset,
                a_len: n,
                b_start: b_offset,
                b_len: m,
            },
        );
        return;
    };

    let mut x = n as isize;
    let mut y = m as isize;
    let mut steps = Vec::new();
    for d in (0..=final_d).rev() {
        let prev_v = &trace[d];
        let d_i = d as isize;
        let k = x - y;
        let prev_k = if d == 0 {
            0
        } else if k == -d_i
            || (k != d_i && prev_v[(k - 1 + offset) as usize] < prev_v[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = if d == 0 {
            0
        } else {
            prev_v[(prev_k + offset) as usize]
        };
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            steps.push(DiffOp::Equal {
                a_start: a_offset + (x - 1) as usize,
                b_start: b_offset + (y - 1) as usize,
                len: 1,
            });
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == prev_x {
                steps.push(DiffOp::Replace {
                    a_start: a_offset + prev_x as usize,
                    a_len: 0,
                    b_start: b_offset + prev_y as usize,
                    b_len: 1,
                });
            } else {
                steps.push(DiffOp::Replace {
                    a_start: a_offset + prev_x as usize,
                    a_len: 1,
                    b_start: b_offset + prev_y as usize,
                    b_len: 0,
                });
            }
            x = prev_x;
            y = prev_y;
        }
    }

    for step in steps.into_iter().rev() {
        push_diff_op(ops, step);
    }
}

fn diff_recursive<T: Eq + std::hash::Hash>(
    a: &[T],
    b: &[T],
    a_offset: usize,
    b_offset: usize,
    max_myers_d: usize,
    ops: &mut Vec<DiffOp>,
) {
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    if prefix > 0 {
        push_diff_op(
            ops,
            DiffOp::Equal {
                a_start: a_offset,
                b_start: b_offset,
                len: prefix,
            },
        );
    }

    let a_rest = &a[prefix..];
    let b_rest = &b[prefix..];
    let a_off = a_offset + prefix;
    let b_off = b_offset + prefix;

    let mut suffix = 0usize;
    while suffix < a_rest.len()
        && suffix < b_rest.len()
        && a_rest[a_rest.len() - 1 - suffix] == b_rest[b_rest.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a_rest[..a_rest.len() - suffix];
    let b_mid = &b_rest[..b_rest.len() - suffix];

    if a_mid.is_empty() && b_mid.is_empty() {
        if suffix > 0 {
            push_diff_op(
                ops,
                DiffOp::Equal {
                    a_start: a_off,
                    b_start: b_off,
                    len: suffix,
                },
            );
        }
        return;
    }
    if a_mid.is_empty() || b_mid.is_empty() {
        push_diff_op(
            ops,
            DiffOp::Replace {
                a_start: a_off,
                a_len: a_mid.len(),
                b_start: b_off,
                b_len: b_mid.len(),
            },
        );
    } else {
        let anchors = find_patience_anchors(a_mid, b_mid);
        if !anchors.is_empty() {
            let mut cur_a = 0usize;
            let mut cur_b = 0usize;
            for (anchor_a, anchor_b) in anchors {
                if anchor_a > cur_a || anchor_b > cur_b {
                    diff_recursive(
                        &a_mid[cur_a..anchor_a],
                        &b_mid[cur_b..anchor_b],
                        a_off + cur_a,
                        b_off + cur_b,
                        max_myers_d,
                        ops,
                    );
                }
                push_diff_op(
                    ops,
                    DiffOp::Equal {
                        a_start: a_off + anchor_a,
                        b_start: b_off + anchor_b,
                        len: 1,
                    },
                );
                cur_a = anchor_a + 1;
                cur_b = anchor_b + 1;
            }
            if cur_a < a_mid.len() || cur_b < b_mid.len() {
                diff_recursive(
                    &a_mid[cur_a..],
                    &b_mid[cur_b..],
                    a_off + cur_a,
                    b_off + cur_b,
                    max_myers_d,
                    ops,
                );
            }
        } else if let Some((start_a, start_b, match_len)) = find_histogram_anchor(a_mid, b_mid) {
            if start_a > 0 || start_b > 0 {
                diff_recursive(
                    &a_mid[..start_a],
                    &b_mid[..start_b],
                    a_off,
                    b_off,
                    max_myers_d,
                    ops,
                );
            }
            push_diff_op(
                ops,
                DiffOp::Equal {
                    a_start: a_off + start_a,
                    b_start: b_off + start_b,
                    len: match_len,
                },
            );
            let after_a = start_a + match_len;
            let after_b = start_b + match_len;
            if after_a < a_mid.len() || after_b < b_mid.len() {
                diff_recursive(
                    &a_mid[after_a..],
                    &b_mid[after_b..],
                    a_off + after_a,
                    b_off + after_b,
                    max_myers_d,
                    ops,
                );
            }
        } else {
            myers_diff_slice(a_mid, b_mid, a_off, b_off, max_myers_d, ops);
        }
    }

    if suffix > 0 {
        push_diff_op(
            ops,
            DiffOp::Equal {
                a_start: a_off + a_mid.len(),
                b_start: b_off + b_mid.len(),
                len: suffix,
            },
        );
    }
}

fn diff_lines(a: &[String], b: &[String]) -> Vec<DiffOp> {
    let mut ops = Vec::new();
    diff_recursive(a, b, 0, 0, MAX_MYERS_DISTANCE, &mut ops);
    ops
}

fn tokenize_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        } else if ch == ' ' || ch == '\t' {
            let start = i;
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        } else {
            tokens.push(ch.to_string());
            i += 1;
        }
    }
    tokens
}

fn push_inline_token(out: &mut Vec<InlineToken>, text: &str, changed: bool) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.changed == changed {
            last.text.push_str(text);
            return;
        }
    }
    out.push(InlineToken {
        text: text.to_owned(),
        changed,
    });
}

fn compute_line_pair_tokens(ours: &str, theirs: &str) -> (Vec<InlineToken>, Vec<InlineToken>) {
    if ours == theirs {
        return (
            if ours.is_empty() {
                Vec::new()
            } else {
                vec![InlineToken {
                    text: ours.to_owned(),
                    changed: false,
                }]
            },
            if theirs.is_empty() {
                Vec::new()
            } else {
                vec![InlineToken {
                    text: theirs.to_owned(),
                    changed: false,
                }]
            },
        );
    }

    let a_tokens = tokenize_line(ours);
    let b_tokens = tokenize_line(theirs);
    if a_tokens.len() > MAX_INTRALINE_TOKENS || b_tokens.len() > MAX_INTRALINE_TOKENS {
        return (
            if ours.is_empty() {
                Vec::new()
            } else {
                vec![InlineToken {
                    text: ours.to_owned(),
                    changed: true,
                }]
            },
            if theirs.is_empty() {
                Vec::new()
            } else {
                vec![InlineToken {
                    text: theirs.to_owned(),
                    changed: true,
                }]
            },
        );
    }

    let mut ops = Vec::new();
    diff_recursive(&a_tokens, &b_tokens, 0, 0, 512, &mut ops);
    let mut ours_out = Vec::new();
    let mut theirs_out = Vec::new();

    for op in ops {
        match op {
            DiffOp::Equal {
                a_start,
                b_start,
                len,
            } => {
                for tok in &a_tokens[a_start..a_start + len] {
                    push_inline_token(&mut ours_out, tok, false);
                }
                for tok in &b_tokens[b_start..b_start + len] {
                    push_inline_token(&mut theirs_out, tok, false);
                }
            }
            DiffOp::Replace {
                a_start,
                a_len,
                b_start,
                b_len,
            } => {
                for tok in &a_tokens[a_start..a_start + a_len] {
                    push_inline_token(&mut ours_out, tok, true);
                }
                for tok in &b_tokens[b_start..b_start + b_len] {
                    push_inline_token(&mut theirs_out, tok, true);
                }
            }
        }
    }

    (ours_out, theirs_out)
}

fn compute_hunk_tokens(
    ours_lines: &[String],
    theirs_lines: &[String],
) -> (Vec<Vec<InlineToken>>, Vec<Vec<InlineToken>>) {
    let pair_count = ours_lines.len().min(theirs_lines.len());
    let mut ours_tokens = Vec::with_capacity(ours_lines.len());
    let mut theirs_tokens = Vec::with_capacity(theirs_lines.len());

    for idx in 0..pair_count {
        let (o, t) = compute_line_pair_tokens(&ours_lines[idx], &theirs_lines[idx]);
        ours_tokens.push(o);
        theirs_tokens.push(t);
    }
    for line in &ours_lines[pair_count..] {
        ours_tokens.push(if line.is_empty() {
            Vec::new()
        } else {
            vec![InlineToken {
                text: line.clone(),
                changed: true,
            }]
        });
    }
    for line in &theirs_lines[pair_count..] {
        theirs_tokens.push(if line.is_empty() {
            Vec::new()
        } else {
            vec![InlineToken {
                text: line.clone(),
                changed: true,
            }]
        });
    }

    (ours_tokens, theirs_tokens)
}

fn spans_from_ops(ops: &[DiffOp], is_ours: bool) -> Vec<ChangeSpan> {
    ops.iter()
        .filter_map(|&op| match op {
            DiffOp::Replace {
                a_start,
                a_len,
                b_start,
                b_len,
            } => Some(ChangeSpan {
                base_start: a_start,
                base_end: a_start + a_len,
                side_start: b_start,
                side_end: b_start + b_len,
                is_ours,
            }),
            DiffOp::Equal { .. } => None,
        })
        .collect()
}

fn spans_conflict_or_touch(cluster_start: usize, cluster_end: usize, next: &ChangeSpan) -> bool {
    let cluster_is_insert = cluster_start == cluster_end;
    let next_is_insert = next.base_start == next.base_end;
    if cluster_is_insert && next_is_insert {
        next.base_start == cluster_start
    } else if cluster_is_insert || next_is_insert {
        next.base_start <= cluster_end && next.base_end >= cluster_start
    } else {
        next.base_start < cluster_end
    }
}

fn reconstruct_side_slice(
    base: &[String],
    side: &[String],
    spans: &[ChangeSpan],
    cluster_start: usize,
    cluster_end: usize,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut base_cursor = cluster_start;
    for span in spans {
        if span.base_start > base_cursor {
            out.extend_from_slice(&base[base_cursor..span.base_start]);
        }
        out.extend_from_slice(&side[span.side_start..span.side_end]);
        base_cursor = span.base_end;
    }
    if base_cursor < cluster_end {
        out.extend_from_slice(&base[base_cursor..cluster_end]);
    }
    out
}

fn push_unchanged_segment(
    segments: &mut Vec<MergeSegment>,
    lines: &[String],
    ours_start_line: usize,
    theirs_start_line: usize,
) {
    if lines.is_empty() {
        return;
    }
    if let Some(MergeSegment::Unchanged {
        lines: existing, ..
    }) = segments.last_mut()
    {
        existing.extend_from_slice(lines);
        return;
    }
    segments.push(MergeSegment::Unchanged {
        lines: lines.to_vec(),
        ours_start_line,
        theirs_start_line,
    });
}

fn segment_display_lines(segment: &MergeSegment, hunks: &[ConflictHunk]) -> Option<Vec<String>> {
    match segment {
        MergeSegment::Unchanged { lines, .. }
        | MergeSegment::AutoMergedOurs { lines, .. }
        | MergeSegment::AutoMergedTheirs { lines, .. }
        | MergeSegment::AutoMergedIdentical { lines, .. } => Some(lines.clone()),
        MergeSegment::Conflict { hunk_index } => {
            hunks.get(*hunk_index).map(|h| h.ours_lines.clone())
        }
    }
}

fn populate_context_and_guards(
    segments: &[MergeSegment],
    hunks: &mut [ConflictHunk],
    total_lines: usize,
) {
    for hunk in hunks.iter_mut() {
        let seg_idx = hunk.segment_index;

        let mut before = Vec::new();
        for prev_idx in (0..seg_idx).rev() {
            if matches!(segments[prev_idx], MergeSegment::Conflict { .. }) {
                break;
            }
            if let Some(lines) = segment_display_lines(&segments[prev_idx], &[]) {
                for line in lines.iter().rev() {
                    before.push(line.clone());
                    if before.len() >= MAX_CONTEXT_LINES {
                        break;
                    }
                }
            }
            if before.len() >= MAX_CONTEXT_LINES {
                break;
            }
        }
        before.reverse();
        hunk.context_before = before;

        let mut after = Vec::new();
        for segment in &segments[(seg_idx + 1)..] {
            if matches!(segment, MergeSegment::Conflict { .. }) {
                break;
            }
            if let Some(lines) = segment_display_lines(segment, &[]) {
                for line in lines {
                    after.push(line);
                    if after.len() >= MAX_CONTEXT_LINES {
                        break;
                    }
                }
            }
            if after.len() >= MAX_CONTEXT_LINES {
                break;
            }
        }
        hunk.context_after = after;

        let max_side_lines = hunk.ours_lines.len().max(hunk.theirs_lines.len());
        let spans_large = total_lines > LARGE_HUNK_FILE_THRESHOLD
            && max_side_lines.saturating_mul(100)
                > total_lines.saturating_mul(LARGE_HUNK_PERCENT_THRESHOLD);
        let has_header_decl = hunk
            .ours_lines
            .iter()
            .chain(hunk.theirs_lines.iter())
            .any(|line| line_contains_header_guard_or_generated_include(line));

        hunk.requires_concatenation_override = spans_large || has_header_decl;
        hunk.concatenation_warning_reason = match (has_header_decl, spans_large) {
            (true, true) => Some(ConcatenationWarningReason::Both),
            (true, false) => Some(ConcatenationWarningReason::HeaderGuardOrGeneratedInclude),
            (false, true) => Some(ConcatenationWarningReason::SpansLargePortionOfFile),
            (false, false) => None,
        };
    }
}

fn line_contains_header_guard_or_generated_include(line: &str) -> bool {
    let trimmed = strip_single_line_cpp_comments(line).trim().to_owned();
    is_pragma_once_directive(&trimmed)
        || extract_include_target(&trimmed)
            .is_some_and(|target| target.to_ascii_lowercase().ends_with(".generated.h"))
}

fn finalize_analysis(
    file_path: &str,
    line_ending: LineEnding,
    trailing_newline: bool,
    source_mode: ConflictSourceMode,
    expected_content: String,
    has_base: bool,
    segments: Vec<MergeSegment>,
    mut hunks: Vec<ConflictHunk>,
    auto_merged_ours_hunks: usize,
    auto_merged_theirs_hunks: usize,
    auto_merged_identical_hunks: usize,
) -> MergeAnalysisResult {
    let mut unchanged_line_count = 0usize;
    let mut total_lines = 0usize;
    for segment in &segments {
        match segment {
            MergeSegment::Unchanged { lines, .. } => {
                unchanged_line_count += lines.len();
                total_lines += lines.len();
            }
            MergeSegment::AutoMergedOurs { lines, .. }
            | MergeSegment::AutoMergedTheirs { lines, .. }
            | MergeSegment::AutoMergedIdentical { lines, .. } => {
                total_lines += lines.len();
            }
            MergeSegment::Conflict { hunk_index } => {
                if let Some(hunk) = hunks.get(*hunk_index) {
                    total_lines += hunk.ours_lines.len().max(hunk.theirs_lines.len());
                }
            }
        }
    }

    populate_context_and_guards(&segments, &mut hunks, total_lines);

    let initial_validation = if hunks.is_empty() {
        let mut lines = Vec::new();
        for segment in &segments {
            match segment {
                MergeSegment::Unchanged { lines: s, .. }
                | MergeSegment::AutoMergedOurs { lines: s, .. }
                | MergeSegment::AutoMergedTheirs { lines: s, .. }
                | MergeSegment::AutoMergedIdentical { lines: s, .. } => lines.extend_from_slice(s),
                MergeSegment::Conflict { .. } => {}
            }
        }
        let reconstructed = reconstruct_text(&lines, line_ending, trailing_newline);
        validate_merged_file(file_path, &reconstructed)
    } else {
        MergeValidationResult {
            valid: false,
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    };

    MergeAnalysisResult {
        file_path: file_path.to_owned(),
        line_ending,
        trailing_newline,
        source_mode,
        expected_content,
        total_lines,
        unchanged_line_count,
        auto_merged_ours_hunks,
        auto_merged_theirs_hunks,
        auto_merged_identical_hunks,
        has_base,
        hunks,
        segments,
        initial_validation,
    }
}

pub fn merge_three_way(
    file_path: &str,
    base_text: &str,
    ours_text: &str,
    theirs_text: &str,
    expected_content: String,
    source_mode: ConflictSourceMode,
) -> MergeAnalysisResult {
    let line_ending = detect_line_ending(ours_text, &[base_text, &expected_content, theirs_text]);
    let trailing_newline =
        detect_trailing_newline(ours_text, &[base_text, &expected_content, theirs_text]);

    let base = split_normalized_lines(base_text);
    let ours = split_normalized_lines(ours_text);
    let theirs = split_normalized_lines(theirs_text);

    let ours_ops = diff_lines(&base, &ours);
    let theirs_ops = diff_lines(&base, &theirs);

    let mut all_spans = spans_from_ops(&ours_ops, true);
    all_spans.extend(spans_from_ops(&theirs_ops, false));
    all_spans.sort_unstable_by_key(|span| (span.base_start, span.base_end, !span.is_ours));

    let mut segments: Vec<MergeSegment> = Vec::new();
    let mut hunks: Vec<ConflictHunk> = Vec::new();
    let mut auto_merged_ours_hunks = 0usize;
    let mut auto_merged_theirs_hunks = 0usize;
    let mut auto_merged_identical_hunks = 0usize;

    let mut base_pos = 0usize;
    let mut ours_pos = 0usize;
    let mut theirs_pos = 0usize;
    let mut span_idx = 0usize;

    while span_idx < all_spans.len() {
        let mut cluster_start = all_spans[span_idx].base_start;
        let mut cluster_end = all_spans[span_idx].base_end;
        let cluster_first = span_idx;
        span_idx += 1;

        while span_idx < all_spans.len()
            && spans_conflict_or_touch(cluster_start, cluster_end, &all_spans[span_idx])
        {
            cluster_start = cluster_start.min(all_spans[span_idx].base_start);
            cluster_end = cluster_end.max(all_spans[span_idx].base_end);
            span_idx += 1;
        }

        if cluster_start > base_pos {
            let eq_len = cluster_start - base_pos;
            push_unchanged_segment(
                &mut segments,
                &base[base_pos..cluster_start],
                ours_pos + 1,
                theirs_pos + 1,
            );
            ours_pos += eq_len;
            theirs_pos += eq_len;
        }

        let cluster = &all_spans[cluster_first..span_idx];
        let ours_spans: Vec<ChangeSpan> = cluster.iter().copied().filter(|s| s.is_ours).collect();
        let theirs_spans: Vec<ChangeSpan> =
            cluster.iter().copied().filter(|s| !s.is_ours).collect();

        let base_slice = base[cluster_start..cluster_end].to_vec();
        let ours_slice =
            reconstruct_side_slice(&base, &ours, &ours_spans, cluster_start, cluster_end);
        let theirs_slice =
            reconstruct_side_slice(&base, &theirs, &theirs_spans, cluster_start, cluster_end);

        let ours_line_start = ours_pos + 1;
        let theirs_line_start = theirs_pos + 1;
        let base_line_start = cluster_start + 1;

        match (!ours_spans.is_empty(), !theirs_spans.is_empty()) {
            (true, false) => {
                auto_merged_ours_hunks += 1;
                segments.push(MergeSegment::AutoMergedOurs {
                    lines: ours_slice.clone(),
                    base_lines: base_slice,
                    ours_start_line: ours_line_start,
                });
            }
            (false, true) => {
                auto_merged_theirs_hunks += 1;
                segments.push(MergeSegment::AutoMergedTheirs {
                    lines: theirs_slice.clone(),
                    base_lines: base_slice,
                    theirs_start_line: theirs_line_start,
                });
            }
            (true, true) if ours_slice == theirs_slice => {
                auto_merged_identical_hunks += 1;
                segments.push(MergeSegment::AutoMergedIdentical {
                    lines: ours_slice.clone(),
                    ours_start_line: ours_line_start,
                    theirs_start_line: theirs_line_start,
                });
            }
            (true, true) => {
                let mut lead = 0usize;
                while lead < ours_slice.len()
                    && lead < theirs_slice.len()
                    && ours_slice[lead] == theirs_slice[lead]
                {
                    lead += 1;
                }
                let mut trail = 0usize;
                while trail < ours_slice.len() - lead
                    && trail < theirs_slice.len() - lead
                    && ours_slice[ours_slice.len() - 1 - trail]
                        == theirs_slice[theirs_slice.len() - 1 - trail]
                {
                    trail += 1;
                }

                if lead > 0 {
                    auto_merged_identical_hunks += 1;
                    segments.push(MergeSegment::AutoMergedIdentical {
                        lines: ours_slice[..lead].to_vec(),
                        ours_start_line: ours_line_start,
                        theirs_start_line: theirs_line_start,
                    });
                }

                let mid_ours = ours_slice[lead..ours_slice.len() - trail].to_vec();
                let mid_theirs = theirs_slice[lead..theirs_slice.len() - trail].to_vec();
                let (ours_tokens, theirs_tokens) = compute_hunk_tokens(&mid_ours, &mid_theirs);
                let hunk_index = hunks.len();
                let segment_index = segments.len();

                let ours_start_line = ours_line_start + lead;
                let ours_end_line = ours_start_line + mid_ours.len().saturating_sub(1);
                let theirs_start_line = theirs_line_start + lead;
                let theirs_end_line = theirs_start_line + mid_theirs.len().saturating_sub(1);
                let base_end_line = base_line_start + base_slice.len().saturating_sub(1);

                hunks.push(ConflictHunk {
                    hunk_index,
                    segment_index,
                    base_lines: Some(base_slice),
                    ours_lines: mid_ours,
                    theirs_lines: mid_theirs,
                    ours_tokens,
                    theirs_tokens,
                    ours_start_line,
                    ours_end_line,
                    theirs_start_line,
                    theirs_end_line,
                    base_start_line: Some(base_line_start),
                    base_end_line: Some(base_end_line),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                    requires_concatenation_override: false,
                    concatenation_warning_reason: None,
                });
                segments.push(MergeSegment::Conflict { hunk_index });

                if trail > 0 {
                    auto_merged_identical_hunks += 1;
                    segments.push(MergeSegment::AutoMergedIdentical {
                        lines: ours_slice[ours_slice.len() - trail..].to_vec(),
                        ours_start_line: ours_line_start + ours_slice.len() - trail,
                        theirs_start_line: theirs_line_start + theirs_slice.len() - trail,
                    });
                }
            }
            (false, false) => {}
        }

        base_pos = cluster_end;
        ours_pos += ours_slice.len();
        theirs_pos += theirs_slice.len();
    }

    if base_pos < base.len() {
        push_unchanged_segment(
            &mut segments,
            &base[base_pos..],
            ours_pos + 1,
            theirs_pos + 1,
        );
    }

    finalize_analysis(
        file_path,
        line_ending,
        trailing_newline,
        source_mode,
        expected_content,
        true,
        segments,
        hunks,
        auto_merged_ours_hunks,
        auto_merged_theirs_hunks,
        auto_merged_identical_hunks,
    )
}

pub fn merge_two_way(
    file_path: &str,
    ours_text: &str,
    theirs_text: &str,
    expected_content: String,
    source_mode: ConflictSourceMode,
) -> MergeAnalysisResult {
    let line_ending = detect_line_ending(ours_text, &[&expected_content, theirs_text]);
    let trailing_newline = detect_trailing_newline(ours_text, &[&expected_content, theirs_text]);

    let ours = split_normalized_lines(ours_text);
    let theirs = split_normalized_lines(theirs_text);
    let ops = diff_lines(&ours, &theirs);

    let mut segments = Vec::new();
    let mut hunks = Vec::new();

    for op in ops {
        match op {
            DiffOp::Equal {
                a_start,
                b_start,
                len,
            } => {
                push_unchanged_segment(
                    &mut segments,
                    &ours[a_start..a_start + len],
                    a_start + 1,
                    b_start + 1,
                );
            }
            DiffOp::Replace {
                a_start,
                a_len,
                b_start,
                b_len,
            } => {
                let ours_slice = ours[a_start..a_start + a_len].to_vec();
                let theirs_slice = theirs[b_start..b_start + b_len].to_vec();
                let (ours_tokens, theirs_tokens) = compute_hunk_tokens(&ours_slice, &theirs_slice);
                let hunk_index = hunks.len();
                let segment_index = segments.len();

                hunks.push(ConflictHunk {
                    hunk_index,
                    segment_index,
                    base_lines: None,
                    ours_lines: ours_slice,
                    theirs_lines: theirs_slice,
                    ours_tokens,
                    theirs_tokens,
                    ours_start_line: a_start + 1,
                    ours_end_line: a_start + a_len.max(1),
                    theirs_start_line: b_start + 1,
                    theirs_end_line: b_start + b_len.max(1),
                    base_start_line: None,
                    base_end_line: None,
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                    requires_concatenation_override: false,
                    concatenation_warning_reason: None,
                });
                segments.push(MergeSegment::Conflict { hunk_index });
            }
        }
    }

    finalize_analysis(
        file_path,
        line_ending,
        trailing_newline,
        source_mode,
        expected_content,
        false,
        segments,
        hunks,
        0,
        0,
        0,
    )
}

fn normalize_glued_lore_markers(content: &str) -> String {
    let mut out = String::with_capacity(content.len() + 32);
    for raw_line in content.split_inclusive('\n') {
        let (line_body, eol) = if let Some(stripped) = raw_line.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = raw_line.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (raw_line, "")
        };

        let mut remaining = line_body;
        while !remaining.is_empty() {
            if let Some(pos) = find_glued_marker(remaining) {
                if pos > 0 {
                    out.push_str(&remaining[..pos]);
                    out.push_str(if eol.is_empty() { "\n" } else { eol });
                }
                let marker_slice = &remaining[pos..];
                let marker_len = marker_token_len(marker_slice);
                out.push_str(&marker_slice[..marker_len]);
                remaining = &marker_slice[marker_len..];
                if !remaining.is_empty() && find_glued_marker(remaining) == Some(0) {
                    out.push_str(if eol.is_empty() { "\n" } else { eol });
                }
            } else {
                out.push_str(remaining);
                break;
            }
        }
        out.push_str(eol);
    }
    out
}

fn marker_token_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let Some(&first) = bytes.first() else {
        return 0;
    };
    if !matches!(first, b'<' | b'>' | b'|' | b'=') {
        return 0;
    }
    let mut count = 0usize;
    while count < bytes.len() && bytes[count] == first {
        count += 1;
    }
    if first == b'=' {
        return count;
    }
    if count < text.len() && matches!(bytes[count], b' ' | b'\t') {
        let mut end = count;
        while end < bytes.len() {
            if let Some(next_pos) = find_marker_at_offset(&text[end..]) {
                return end + next_pos;
            }
            end += 1;
        }
        return text.len();
    }
    count
}

fn find_marker_at_offset(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() {
        if let Some(ch) = bytes.get(i).copied() {
            if matches!(ch, b'<' | b'>' | b'|' | b'=') {
                let mut run = 0usize;
                while i + run < bytes.len() && bytes[i + run] == ch {
                    run += 1;
                }
                if run >= 7 {
                    let after = i + run;
                    let valid_end = after == bytes.len()
                        || (ch != b'=' && matches!(bytes[after], b' ' | b'\t'));
                    if valid_end {
                        return Some(i);
                    }
                }
                i += run;
                continue;
            }
        }
        i += 1;
    }
    None
}

fn find_glued_marker(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if matches!(ch, b'<' | b'>' | b'|' | b'=') {
            let mut run = 0usize;
            while i + run < bytes.len() && bytes[i + run] == ch {
                run += 1;
            }
            if run >= 7 && i > 0 {
                let after = i + run;
                let valid_end =
                    after == bytes.len() || (ch != b'=' && matches!(bytes[after], b' ' | b'\t'));
                if valid_end {
                    return Some(i);
                }
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

struct ParsedMarkerSides {
    base: Option<String>,
    ours: String,
    theirs: String,
}

fn parse_conflicted_workspace_text(raw: &str) -> Option<ParsedMarkerSides> {
    let normalized_markers = normalize_glued_lore_markers(raw);
    let eol = match detect_line_ending(raw, &[]) {
        LineEnding::CrLf => "\r\n",
        LineEnding::Lf => "\n",
    };
    let trailing_newline = detect_trailing_newline(raw, &[]);
    let lines = split_normalized_lines(&normalized_markers);

    enum State {
        Normal,
        Ours,
        Base,
        Theirs,
    }

    let mut state = State::Normal;
    let mut ours_lines: Vec<String> = Vec::new();
    let mut base_lines: Vec<String> = Vec::new();
    let mut theirs_lines: Vec<String> = Vec::new();
    let mut conflict_count = 0usize;
    let mut saw_base_in_current = false;
    let mut all_had_base = true;

    for line in &lines {
        let trimmed = line.trim_start();
        match state {
            State::Normal => {
                if trimmed.starts_with("<<<<<<<") {
                    state = State::Ours;
                    saw_base_in_current = false;
                } else if trimmed.starts_with(">>>>>>>")
                    || trimmed.starts_with("|||||||")
                    || trimmed == "======="
                    || trimmed.starts_with("======= ")
                {
                    return None;
                } else {
                    ours_lines.push(line.clone());
                    base_lines.push(line.clone());
                    theirs_lines.push(line.clone());
                }
            }
            State::Ours => {
                if trimmed.starts_with("|||||||") {
                    saw_base_in_current = true;
                    state = State::Base;
                } else if trimmed == "=======" || trimmed.starts_with("======= ") {
                    if !saw_base_in_current {
                        all_had_base = false;
                    }
                    state = State::Theirs;
                } else if trimmed.starts_with("<<<<<<<") || trimmed.starts_with(">>>>>>>") {
                    return None;
                } else {
                    ours_lines.push(line.clone());
                }
            }
            State::Base => {
                if trimmed == "=======" || trimmed.starts_with("======= ") {
                    state = State::Theirs;
                } else if trimmed.starts_with("<<<<<<<")
                    || trimmed.starts_with("|||||||")
                    || trimmed.starts_with(">>>>>>>")
                {
                    return None;
                } else {
                    base_lines.push(line.clone());
                }
            }
            State::Theirs => {
                if trimmed.starts_with(">>>>>>>") {
                    conflict_count += 1;
                    state = State::Normal;
                } else if trimmed.starts_with("<<<<<<<")
                    || trimmed.starts_with("|||||||")
                    || trimmed == "======="
                    || trimmed.starts_with("======= ")
                {
                    return None;
                } else {
                    theirs_lines.push(line.clone());
                }
            }
        }
    }

    if !matches!(state, State::Normal) || conflict_count == 0 {
        return None;
    }

    let join_side = |items: &[String]| -> String {
        if items.is_empty() {
            return String::new();
        }
        let mut s = items.join(eol);
        if trailing_newline {
            s.push_str(eol);
        }
        s
    };

    Some(ParsedMarkerSides {
        base: if all_had_base {
            Some(join_side(&base_lines))
        } else {
            None
        },
        ours: join_side(&ours_lines),
        theirs: join_side(&theirs_lines),
    })
}

pub fn analyze_conflict_sources(
    file_path: &str,
    workspace_content: String,
    base_content: Option<String>,
    ours_content: Option<String>,
    theirs_content: Option<String>,
) -> MergeAnalysisResult {
    if !has_conflict_marker_lines(&workspace_content) {
        let line_ending = detect_line_ending(&workspace_content, &[]);
        let trailing_newline = detect_trailing_newline(&workspace_content, &[]);
        let lines = split_normalized_lines(&workspace_content);
        let segments = if lines.is_empty() {
            Vec::new()
        } else {
            vec![MergeSegment::Unchanged {
                lines,
                ours_start_line: 1,
                theirs_start_line: 1,
            }]
        };
        return finalize_analysis(
            file_path,
            line_ending,
            trailing_newline,
            ConflictSourceMode::WorkspaceClean,
            workspace_content,
            false,
            segments,
            Vec::new(),
            0,
            0,
            0,
        );
    }

    if let (Some(ours), Some(theirs)) = (ours_content, theirs_content) {
        if let Some(base) = base_content {
            return merge_three_way(
                file_path,
                &base,
                &ours,
                &theirs,
                workspace_content,
                ConflictSourceMode::ThreeWayRevision,
            );
        }
        return merge_two_way(
            file_path,
            &ours,
            &theirs,
            workspace_content,
            ConflictSourceMode::TwoWayFallback,
        );
    }

    if let Some(parsed) = parse_conflicted_workspace_text(&workspace_content) {
        if let Some(base) = parsed.base {
            return merge_three_way(
                file_path,
                &base,
                &parsed.ours,
                &parsed.theirs,
                workspace_content,
                ConflictSourceMode::ThreeWayDiff3Markers,
            );
        }
        return merge_two_way(
            file_path,
            &parsed.ours,
            &parsed.theirs,
            workspace_content,
            ConflictSourceMode::TwoWayFallback,
        );
    }

    // Malformed conflict markers: keep safe read-only validation error without crashing UI.
    let line_ending = detect_line_ending(&workspace_content, &[]);
    let trailing_newline = detect_trailing_newline(&workspace_content, &[]);
    let lines = split_normalized_lines(&workspace_content);
    let validation = validate_merged_file(file_path, &workspace_content);
    let total_lines = lines.len();
    MergeAnalysisResult {
        file_path: file_path.to_owned(),
        line_ending,
        trailing_newline,
        source_mode: ConflictSourceMode::TwoWayFallback,
        expected_content: workspace_content,
        total_lines,
        unchanged_line_count: 0,
        auto_merged_ours_hunks: 0,
        auto_merged_theirs_hunks: 0,
        auto_merged_identical_hunks: 0,
        has_base: false,
        hunks: Vec::new(),
        segments: if lines.is_empty() {
            Vec::new()
        } else {
            vec![MergeSegment::Unchanged {
                lines,
                ours_start_line: 1,
                theirs_start_line: 1,
            }]
        },
        initial_validation: validation,
    }
}

fn file_extension_lower(file_path: &str) -> String {
    Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn strip_single_line_cpp_comments(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_char = false;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            out.push(ch as char);
            if ch == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if ch == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(ch as char);
            if ch == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if ch == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        if ch == b'"' {
            in_string = true;
        } else if ch == b'\'' {
            in_char = true;
        }
        out.push(ch as char);
        i += 1;
    }
    out
}

fn is_pragma_once_directive(cleaned_trimmed: &str) -> bool {
    let Some(after_hash) = cleaned_trimmed.strip_prefix('#') else {
        return false;
    };
    let Some(after_pragma) = after_hash.trim_start().strip_prefix("pragma") else {
        return false;
    };
    if !after_pragma
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        return false;
    }
    let rest = after_pragma.trim_start();
    if let Some(after_once) = rest.strip_prefix("once") {
        after_once.trim().is_empty()
    } else {
        false
    }
}

fn extract_include_target(cleaned_trimmed: &str) -> Option<&str> {
    let after_hash = cleaned_trimmed.strip_prefix('#')?;
    let after_include = after_hash.trim_start().strip_prefix("include")?;
    let rest = after_include.trim_start();
    if let Some(inner) = rest.strip_prefix('"') {
        let end = inner.find('"')?;
        return Some(&inner[..end]);
    }
    if let Some(inner) = rest.strip_prefix('<') {
        let end = inner.find('>')?;
        return Some(&inner[..end]);
    }
    None
}

fn scan_cpp_directives(
    content: &str,
    is_header: bool,
    errors: &mut Vec<MergeValidationIssue>,
    warnings: &mut Vec<MergeValidationIssue>,
) {
    let mut in_block_comment = false;
    let mut raw_string_end: Option<String> = None;
    let mut pragma_once_first_line: Option<usize> = None;
    let mut generated_first_line: Option<usize> = None;
    let mut has_conditional_directive = false;
    let mut brace_depth: usize = 0;
    let mut first_extra_close_line: Option<usize> = None;
    let mut last_unclosed_open_line: Option<usize> = None;
    let mut open_brace_lines: Vec<usize> = Vec::new();

    for (zero_idx, raw_line) in content.split('\n').enumerate() {
        let line_no = zero_idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let bytes = line.as_bytes();
        let mut active = String::with_capacity(line.len());
        let mut i = 0usize;
        let mut in_string = false;
        let mut in_char = false;

        while i < bytes.len() {
            if let Some(ref end_seq) = raw_string_end {
                if line[i..].starts_with(end_seq) {
                    i += end_seq.len();
                    raw_string_end = None;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_block_comment {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                    active.push(' ');
                } else {
                    i += 1;
                }
                continue;
            }
            if in_string {
                active.push(bytes[i] as char);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    active.push(bytes[i] as char);
                } else if bytes[i] == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            if in_char {
                active.push(bytes[i] as char);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    active.push(bytes[i] as char);
                } else if bytes[i] == b'\'' {
                    in_char = false;
                }
                i += 1;
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                break;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if bytes[i] == b'R' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                let prev_is_ident =
                    i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                if !prev_is_ident {
                    if let Some(paren_rel) = line[i + 2..].find('(') {
                        let delim = &line[i + 2..i + 2 + paren_rel];
                        if delim.len() <= 16
                            && !delim
                                .bytes()
                                .any(|b| b.is_ascii_whitespace() || b == b'\\' || b == b')')
                        {
                            raw_string_end = Some(format!("){delim}\""));
                            i = i + 2 + paren_rel + 1;
                            continue;
                        }
                    }
                }
            }
            if bytes[i] == b'"' {
                in_string = true;
                active.push('"');
                i += 1;
                continue;
            }
            if bytes[i] == b'\'' {
                in_char = true;
                active.push('\'');
                i += 1;
                continue;
            }
            if bytes[i] == b'{' {
                brace_depth += 1;
                open_brace_lines.push(line_no);
            } else if bytes[i] == b'}' {
                if brace_depth == 0 {
                    if first_extra_close_line.is_none() {
                        first_extra_close_line = Some(line_no);
                    }
                } else {
                    brace_depth -= 1;
                    open_brace_lines.pop();
                }
            }
            active.push(bytes[i] as char);
            i += 1;
        }

        let trimmed = active.trim();
        if !trimmed.starts_with('#') {
            continue;
        }
        if let Some(directive) = trimmed
            .strip_prefix('#')
            .map(str::trim_start)
            .and_then(|s| s.split_whitespace().next())
        {
            if matches!(directive, "if" | "ifdef" | "ifndef" | "elif" | "else") {
                has_conditional_directive = true;
            }
        }
        if is_pragma_once_directive(trimmed) {
            if let Some(first_line) = pragma_once_first_line {
                errors.push(MergeValidationIssue {
                    severity: MergeValidationSeverity::Error,
                    code: "duplicate_pragma_once".to_owned(),
                    line: line_no,
                    message: format!(
                        "Duplicate '#pragma once' directive (first declared at line {first_line})."
                    ),
                });
            } else {
                pragma_once_first_line = Some(line_no);
            }
            continue;
        }

        if let Some(target) = extract_include_target(trimmed) {
            let is_generated = target.to_ascii_lowercase().ends_with(".generated.h");
            if is_generated {
                if let Some(first_line) = generated_first_line {
                    errors.push(MergeValidationIssue {
                        severity: MergeValidationSeverity::Error,
                        code: "duplicate_generated_header".to_owned(),
                        line: line_no,
                        message: format!(
                            "Duplicate generated header include '{target}' (first declared at line {first_line})."
                        ),
                    });
                } else {
                    generated_first_line = Some(line_no);
                }
            } else if is_header {
                if let Some(first_line) = generated_first_line {
                    errors.push(MergeValidationIssue {
                        severity: MergeValidationSeverity::Error,
                        code: "include_after_generated_header".to_owned(),
                        line: line_no,
                        message: format!(
                            "#include '{target}' appears after '.generated.h' (line {first_line}); Unreal Header Tool requires '.generated.h' to be the last include."
                        ),
                    });
                }
            }
        }
    }

    if let Some(line) = first_extra_close_line {
        let severity = if has_conditional_directive {
            MergeValidationSeverity::Warning
        } else {
            MergeValidationSeverity::Error
        };
        let issue = MergeValidationIssue {
            severity,
            code: "unbalanced_cpp_braces".to_owned(),
            line,
            message: "Unexpected closing brace '}' with no matching '{'.".to_owned(),
        };
        if severity == MergeValidationSeverity::Error {
            errors.push(issue);
        } else {
            warnings.push(issue);
        }
    } else if brace_depth > 0 {
        last_unclosed_open_line = open_brace_lines.last().copied();
        let severity = if has_conditional_directive {
            MergeValidationSeverity::Warning
        } else {
            MergeValidationSeverity::Error
        };
        let issue = MergeValidationIssue {
            severity,
            code: "unbalanced_cpp_braces".to_owned(),
            line: last_unclosed_open_line.unwrap_or(1),
            message: format!(
                "Unclosed brace '{{' ({brace_depth} missing '}}' before end of file)."
            ),
        };
        if severity == MergeValidationSeverity::Error {
            errors.push(issue);
        } else {
            warnings.push(issue);
        }
    }
    let _ = last_unclosed_open_line;
}

pub fn validate_merged_file(file_path: &str, content: &str) -> MergeValidationResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    for (zero_idx, raw_line) in content.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start();
        if trimmed.starts_with("<<<<<<<")
            || trimmed.starts_with(">>>>>>>")
            || trimmed.starts_with("|||||||")
            || trimmed == "======="
            || trimmed.starts_with("======= ")
        {
            errors.push(MergeValidationIssue {
                severity: MergeValidationSeverity::Error,
                code: "remaining_conflict_marker".to_owned(),
                line: zero_idx + 1,
                message: "Unresolved conflict marker remains in the merged content.".to_owned(),
            });
        }
    }

    let ext = file_extension_lower(file_path);
    match ext.as_str() {
        "h" | "hpp" => scan_cpp_directives(content, true, &mut errors, &mut warnings),
        "cpp" | "inl" => scan_cpp_directives(content, false, &mut errors, &mut warnings),
        "json" => {
            if let Err(err) = serde_json::from_str::<serde_json::Value>(content) {
                errors.push(MergeValidationIssue {
                    severity: MergeValidationSeverity::Error,
                    code: "invalid_json".to_owned(),
                    line: err.line().max(1),
                    message: format!("Invalid JSON payload: {err}"),
                });
            }
        }
        _ => {}
    }

    MergeValidationResult {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assemble_with_choice(
        analysis: &MergeAnalysisResult,
        choose_ours: impl Fn(usize) -> bool,
    ) -> String {
        let mut lines = Vec::new();
        for segment in &analysis.segments {
            match segment {
                MergeSegment::Unchanged { lines: s, .. }
                | MergeSegment::AutoMergedOurs { lines: s, .. }
                | MergeSegment::AutoMergedTheirs { lines: s, .. }
                | MergeSegment::AutoMergedIdentical { lines: s, .. } => {
                    lines.extend_from_slice(s);
                }
                MergeSegment::Conflict { hunk_index } => {
                    let hunk = &analysis.hunks[*hunk_index];
                    if choose_ours(*hunk_index) {
                        lines.extend_from_slice(&hunk.ours_lines);
                    } else {
                        lines.extend_from_slice(&hunk.theirs_lines);
                    }
                }
            }
        }
        reconstruct_text(&lines, analysis.line_ending, analysis.trailing_newline)
    }

    #[test]
    fn auto_merges_non_overlapping_top_and_bottom_cpp_edits() {
        let mut base_lines: Vec<String> = (1..=60).map(|i| format!("\t// line {i}")).collect();
        base_lines[0] = "#pragma once".to_owned();
        let mut ours_lines = base_lines.clone();
        let mut theirs_lines = base_lines.clone();
        ours_lines[4] = "\tint32 OursTopValue = 1;".to_owned();
        theirs_lines[55] = "\tint32 TheirsBottomValue = 2;".to_owned();

        let base = format!("{}\n", base_lines.join("\n"));
        let ours = format!("{}\n", ours_lines.join("\n"));
        let theirs = format!("{}\n", theirs_lines.join("\n"));

        let analysis = merge_three_way(
            "Source/Vehicle.cpp",
            &base,
            &ours,
            &theirs,
            "<<<<<<< ours\n=======\n>>>>>>> theirs\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );

        assert!(analysis.hunks.is_empty());
        assert_eq!(analysis.auto_merged_ours_hunks, 1);
        assert_eq!(analysis.auto_merged_theirs_hunks, 1);
        assert!(analysis.initial_validation.valid);

        let merged = assemble_with_choice(&analysis, |_| true);
        assert!(merged.contains("\tint32 OursTopValue = 1;"));
        assert!(merged.contains("\tint32 TheirsBottomValue = 2;"));
    }

    #[test]
    fn isolates_single_conflict_and_preserves_distant_theirs_edit_with_crlf() {
        let mut base_lines: Vec<String> = (1..=900)
            .map(|i| format!("\tint32 Field_{i} = {i};"))
            .collect();
        base_lines[0] = "#include \"Vehicle.h\"".to_owned();
        let mut ours_lines = base_lines.clone();
        let mut theirs_lines = base_lines.clone();
        ours_lines[39] = "\tfloat MaxSpeed = 42.0f;".to_owned();
        theirs_lines[39] = "\tfloat MaxSpeed = 55.0f;".to_owned();
        theirs_lines[799] = "\tbool bTeammateFeature = true;".to_owned();

        let base = format!("{}\r\n", base_lines.join("\r\n"));
        let ours = format!("{}\r\n", ours_lines.join("\r\n"));
        let theirs = format!("{}\r\n", theirs_lines.join("\r\n"));

        let analysis = merge_three_way(
            "Source/Vehicle.cpp",
            &base,
            &ours,
            &theirs,
            "<<<<<<< ours\r\n=======\r\n>>>>>>> theirs\r\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );

        assert_eq!(analysis.line_ending, LineEnding::CrLf);
        assert!(analysis.trailing_newline);
        assert_eq!(analysis.hunks.len(), 1);
        assert_eq!(analysis.auto_merged_theirs_hunks, 1);
        assert_eq!(analysis.hunks[0].ours_start_line, 40);
        assert_eq!(analysis.hunks[0].context_before.len(), 3);
        assert_eq!(analysis.hunks[0].context_after.len(), 3);
        assert!(!analysis.hunks[0].requires_concatenation_override);

        let merged = assemble_with_choice(&analysis, |_| true);
        assert!(merged.contains("\r\n"));
        assert!(!merged.replace("\r\n", "").contains('\n'));
        assert!(merged.contains("\tfloat MaxSpeed = 42.0f;\r\n"));
        assert!(merged.contains("\tbool bTeammateFeature = true;\r\n"));
    }

    #[test]
    fn normalizes_crlf_vs_lf_across_thousand_line_file_into_single_hunk() {
        let mut base_lines: Vec<String> = (1..=1000).map(|i| format!("int v{i} = {i};")).collect();
        let mut ours_lines = base_lines.clone();
        let mut theirs_lines = base_lines.clone();
        base_lines[499] = "int targetA = 0;".to_owned();
        base_lines[500] = "int targetB = 0;".to_owned();
        ours_lines[499] = "int targetA = 1;".to_owned();
        ours_lines[500] = "int targetB = 2;".to_owned();
        theirs_lines[499] = "int targetA = 3;".to_owned();
        theirs_lines[500] = "int targetB = 4;".to_owned();

        let base = format!("{}\n", base_lines.join("\n"));
        let ours = format!("{}\r\n", ours_lines.join("\r\n"));
        let theirs = format!("{}\n", theirs_lines.join("\n"));

        let analysis = merge_three_way(
            "Source/Massive.cpp",
            &base,
            &ours,
            &theirs,
            "<<<<<<< ours\n=======\n>>>>>>> theirs\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );

        assert_eq!(analysis.hunks.len(), 1);
        assert_eq!(analysis.hunks[0].ours_lines.len(), 2);
        assert_eq!(analysis.hunks[0].theirs_lines.len(), 2);
        assert_eq!(analysis.hunks[0].ours_start_line, 500);
        assert_eq!(analysis.hunks[0].ours_end_line, 501);
        assert!(!analysis.hunks[0].requires_concatenation_override);
    }

    #[test]
    fn add_add_and_whole_file_marker_fallback_isolates_differing_hunks() {
        let base_lines: Vec<String> = (1..=2000).map(|i| format!("void Func{i}() {{}}")).collect();
        let mut ours_lines = base_lines.clone();
        let mut theirs_lines = base_lines;
        ours_lines[100] = "void Func101() { return; /* ours */ }".to_owned();
        theirs_lines[100] = "void Func101() { return; /* theirs */ }".to_owned();

        let coarse_workspace = format!(
            "<<<<<<< HEAD\n{}\n=======\n{}\n>>>>>>> feature\n",
            ours_lines.join("\n"),
            theirs_lines.join("\n")
        );

        let analysis =
            analyze_conflict_sources("Source/AddAdd.cpp", coarse_workspace, None, None, None);

        assert_eq!(analysis.source_mode, ConflictSourceMode::TwoWayFallback);
        assert_eq!(analysis.hunks.len(), 1);
        assert_eq!(analysis.hunks[0].ours_lines.len(), 1);
        assert_eq!(analysis.hunks[0].theirs_lines.len(), 1);
        assert_eq!(analysis.hunks[0].ours_start_line, 101);
        assert!(analysis.hunks[0].base_lines.is_none());
        assert_eq!(analysis.unchanged_line_count, 1999);
    }

    #[test]
    fn auto_dedupes_identical_edits_on_both_sides() {
        let base = "line1\nline2\nline3\n";
        let ours = "line1\nsame edit\nline3\n";
        let theirs = "line1\nsame edit\nline3\n";

        let analysis = merge_three_way(
            "Source/Same.cpp",
            base,
            ours,
            theirs,
            "<<<<<<< ours\n=======\n>>>>>>> theirs\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );

        assert!(analysis.hunks.is_empty());
        assert_eq!(analysis.auto_merged_identical_hunks, 1);
        assert_eq!(assemble_with_choice(&analysis, |_| true), ours);
    }

    #[test]
    fn flags_header_and_large_hunks_for_concatenation_override() {
        let mut base = vec![
            "#pragma once".to_owned(),
            "#include \"CoreMinimal.h\"".to_owned(),
        ];
        base.push("#include \"Actor.generated.h\"".to_owned());
        base.extend((1..=60).map(|i| format!("int x{i};")));

        let mut ours = base.clone();
        let mut theirs = base.clone();
        ours[0] = "#pragma once // ours".to_owned();
        theirs[0] = "#pragma once // theirs".to_owned();
        let header_analysis = merge_three_way(
            "Source/Actor.h",
            &base.join("\n"),
            &ours.join("\n"),
            &theirs.join("\n"),
            "<<<<<<< ours\n=======\n>>>>>>> theirs\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );
        assert_eq!(header_analysis.hunks.len(), 1);
        assert!(header_analysis.hunks[0].requires_concatenation_override);
        assert_eq!(
            header_analysis.hunks[0].concatenation_warning_reason,
            Some(ConcatenationWarningReason::HeaderGuardOrGeneratedInclude)
        );

        let large_base: Vec<String> = (1..=100).map(|i| format!("int base{i};")).collect();
        let large_ours: Vec<String> = (1..=100).map(|i| format!("int ours{i};")).collect();
        let large_theirs: Vec<String> = (1..=100).map(|i| format!("int theirs{i};")).collect();
        let large_analysis = merge_three_way(
            "Source/Large.cpp",
            &large_base.join("\n"),
            &large_ours.join("\n"),
            &large_theirs.join("\n"),
            "<<<<<<< ours\n=======\n>>>>>>> theirs\n".to_owned(),
            ConflictSourceMode::ThreeWayRevision,
        );
        assert_eq!(large_analysis.hunks.len(), 1);
        assert!(large_analysis.hunks[0].requires_concatenation_override);
        assert_eq!(
            large_analysis.hunks[0].concatenation_warning_reason,
            Some(ConcatenationWarningReason::SpansLargePortionOfFile)
        );
    }

    #[test]
    fn validates_cpp_uht_markers_and_json_structural_guards() {
        let bad_header = "\
#pragma once
#include \"CoreMinimal.h\"
#include \"Hero.generated.h\"
#include \"LateInclude.h\"
#pragma once // duplicate
#include \"Hero.generated.h\"
";
        let header_result = validate_merged_file("Source/Hero.h", bad_header);
        assert!(!header_result.valid);
        let codes: Vec<&str> = header_result
            .errors
            .iter()
            .map(|e| e.code.as_str())
            .collect();
        assert!(codes.contains(&"include_after_generated_header"));
        assert!(codes.contains(&"duplicate_pragma_once"));
        assert!(codes.contains(&"duplicate_generated_header"));

        let commented_header = "\
#pragma once
/*
#pragma once
#include \"Fake.generated.h\"
*/
const char* Raw = R\"END(
#pragma once
#include \"AlsoFake.generated.h\"
)END\";
#include \"CoreMinimal.h\"
#include \"Hero.generated.h\"
";
        assert!(validate_merged_file("Source/Hero.h", commented_header).valid);

        let marker_result =
            validate_merged_file("Source/Hero.cpp", "int a = 1;\n<<<<<<< ours\nint b = 2;\n");
        assert!(!marker_result.valid);
        assert_eq!(marker_result.errors[0].code, "remaining_conflict_marker");
        assert_eq!(marker_result.errors[0].line, 2);

        let bad_json = "{\"id\":\"TASK-001\"}{\"id\":\"TASK-001\"}";
        let json_result = validate_merged_file(".boards/cards/TASK-001.json", bad_json);
        assert!(!json_result.valid);
        assert_eq!(json_result.errors[0].code, "invalid_json");

        let trailing_comma_json = "{\n\t\"id\": \"TASK-001\",\n}\n";
        assert!(!validate_merged_file("data.json", trailing_comma_json).valid);

        let valid_json = "{\n\t\"id\": \"TASK-001\"\n}\n";
        assert!(validate_merged_file(".boards/cards/TASK-001.json", valid_json).valid);
    }

    #[test]
    fn computes_intraline_token_diff_for_modified_lines() {
        let (ours, theirs) =
            compute_line_pair_tokens("\tfloat MaxSpeed = 42.0f;", "\tfloat MaxSpeed = 55.0f;");
        assert!(ours.iter().any(|t| t.changed && t.text == "42"));
        assert!(theirs.iter().any(|t| t.changed && t.text == "55"));
        assert!(ours
            .iter()
            .any(|t| !t.changed && t.text.contains("MaxSpeed")));
    }

    #[test]
    fn detects_unbalanced_cpp_braces_outside_comments_and_strings() {
        let valid_with_noise = r#"
void Foo() {
    // }
    const char* s = "{{{";
    const char c = '}';
    const char* raw = R"RAW(}}})RAW";
}
"#;
        let ok = validate_merged_file("Source/Foo.cpp", valid_with_noise);
        assert!(ok.valid);
        assert!(ok.warnings.is_empty());

        let unclosed = "void Foo() {\n    if (true) {\n        return;\n}\n";
        let err = validate_merged_file("Source/Foo.cpp", unclosed);
        assert!(!err.valid);
        assert!(err.errors.iter().any(|i| i.code == "unbalanced_cpp_braces"));

        let conditional = "#ifdef PLATFORM_WINDOWS\nvoid Foo() {\n#else\nvoid Foo() {\n#endif\n}\n";
        let warn = validate_merged_file("Source/Foo.cpp", conditional);
        assert!(warn.valid);
        assert!(warn
            .warnings
            .iter()
            .any(|i| i.code == "unbalanced_cpp_braces"));
    }
}
