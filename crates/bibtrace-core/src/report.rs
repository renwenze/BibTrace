use crate::errata::{
    compute_errata_process_stats, compute_tex_citation_impact, describe_entry_errata_process,
};
use crate::models::*;
use crate::normalize::{fold_latin_diacritics, strip_outer_protective_braces};
use crate::providers::sanitize_report_record_url;
use anyhow::{anyhow, Context, Result};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use lopdf::{dictionary, Document, Object, Stream};
use once_cell::sync::Lazy;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

/// Escapes untrusted BibTeX or third-party strings for safe HTML embedding (Sec 9.3, A14).
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Safely serializes JSON for inline `<script type="application/json">` inside standalone HTML,
/// escaping `</script>` and HTML comment openers so malicious titles can never break out of script tags (A14).
pub fn safe_json_for_html_script<T: serde::Serialize>(val: &T) -> Result<String> {
    let raw = serde_json::to_string(val)?;
    Ok(raw
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026"))
}

/// Atomically writes bytes to a sibling temporary file, verifies non-empty integrity (and PDF header if PDF),
/// then renames over target path so failures or locked targets never corrupt existing files (Sec 7.4, A24).
pub fn atomic_write_export(target: &Path, content: &[u8], is_pdf: bool) -> Result<()> {
    if content.is_empty() {
        return Err(anyhow!("Refusing to write empty report output"));
    }
    if is_pdf && !content.starts_with(b"%PDF-") {
        return Err(anyhow!("Generated PDF failed header verification"));
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("report");
    let tmp_name = format!(".{}.{}.tmp", file_name, uuid::Uuid::new_v4().simple());
    let tmp_path = target.with_file_name(tmp_name);

    {
        let mut f = std::fs::File::create(&tmp_path)
            .with_context(|| format!("Failed to create temporary export file {:?}", tmp_path))?;
        f.write_all(content)?;
        f.sync_all()?;
    }

    // Verify temporary file size on disk before replacing target
    let meta = std::fs::metadata(&tmp_path)?;
    if meta.len() != content.len() as u64 {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(anyhow!("Temporary export file size mismatch during verification"));
    }

    if let Err(e) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "TARGET_WRITE_FAILED: Could not replace target file {:?} ({}). Existing file preserved.",
            target,
            e
        ));
    }
    Ok(())
}

/// Applies export scope filtering to a frozen `RunReportSnapshot`, explicitly recalculating
/// scoped summary counts while preserving `full_total_entries` and filter description (Sec 7.4, A24).
pub fn scope_report_snapshot(
    base: &RunReportSnapshot,
    filter_entry_ids: Option<&[String]>,
    filter_desc: Option<String>,
) -> RunReportSnapshot {
    let Some(allowed_ids) = filter_entry_ids else {
        return base.clone();
    };

    let allowed_set: std::collections::BTreeSet<&str> =
        allowed_ids.iter().map(|s| s.as_str()).collect();
    let filtered_entries: Vec<EntryVerificationResult> = base
        .entries
        .iter()
        .filter(|e| allowed_set.contains(e.entry_id.as_str()))
        .cloned()
        .collect();

    let mut snap = base.clone();
    snap.scope = "FILTERED".to_string();
    snap.filter_description = filter_desc.or_else(|| {
        Some(format!(
            "筛选导出 {} / {} 条 / Filtered {} of {} entries",
            filtered_entries.len(),
            base.full_total_entries,
            filtered_entries.len(),
            base.full_total_entries
        ))
    });
    snap.exported_entries_count = filtered_entries.len();

    // Recompute status and tag distributions strictly over the exported scope denominator!
    let mut p_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut b_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut a_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut t_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending = 0usize;
    let mut papers = 0usize;
    let mut others = 0usize;
    let mut parse_errs = 0usize;

    for e in &filtered_entries {
        if !e.parse_ok {
            parse_errs += 1;
        } else if e.resource_category.is_paper() {
            papers += 1;
        } else {
            others += 1;
        }
        let st_key = serde_json::to_value(e.primary_status)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "UNVERIFIED".to_string());
        *p_counts.entry(st_key).or_insert(0) += 1;

        let eb_key = serde_json::to_value(e.eval_bucket)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "SYSTEM_ERROR".to_string());
        *b_counts.entry(eb_key).or_insert(0) += 1;

        let adj_key = serde_json::to_value(e.adjudicated_by)
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "RULE".to_string());
        *a_counts.entry(adj_key).or_insert(0) += 1;

        if matches!(e.review_state, ReviewState::Pending | ReviewState::Deferred) {
            pending += 1;
        }
        for tag in &e.tags {
            *t_counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }

    snap.overview.counts.total = filtered_entries.len();
    snap.overview.counts.paper_count = papers;
    snap.overview.counts.other_resource_count = others;
    snap.overview.counts.parse_error_count = parse_errs;
    snap.overview.counts.primary_status_counts = p_counts;
    snap.overview.counts.eval_bucket_counts = b_counts;
    snap.overview.counts.adjudicated_by_counts = a_counts;
    snap.overview.counts.tag_counts = t_counts;
    snap.overview.counts.pending_review_entries = pending;
    snap.entries = filtered_entries;

    snap
}

/// Generates a zero-CDN, Swiss-typographic standalone HTML report usable both interactively in any browser
/// AND as the offline print-to-PDF layout document (Sec 7.3 & 7.4).
pub fn render_standalone_html(snap: &RunReportSnapshot, for_pdf_print: bool) -> Result<String> {
    if for_pdf_print {
        return render_swiss_summary_print_html(snap);
    }
    let en = snap.overview.language.starts_with("en");
    let denom = snap.exported_entries_count.max(1);

    let confirmed_cnt = snap
        .entries
        .iter()
        .filter(|e| e.existence == ExistenceStatus::Confirmed)
        .count();
    let unverified_cnt = snap
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.existence,
                ExistenceStatus::IndexOnly
                    | ExistenceStatus::NotFound
                    | ExistenceStatus::InsufficientInput
                    | ExistenceStatus::NotChecked
            )
        })
        .count();
    let error_or_missing_cnt = snap
        .entries
        .iter()
        .filter(|e| !e.incorrect_fields.is_empty() || !e.missing_core.is_empty())
        .count();

    let status_order = [
        ("PASS", "通过 / PASS", "#111318"),
        ("UPDATE_AVAILABLE", "建议更新 / UPDATE_AVAILABLE", "#1D4ED8"),
        ("INCOMPLETE", "信息不全 / INCOMPLETE", "#D97706"),
        ("UNVERIFIED", "未核实 / UNVERIFIED", "#52525B"),
        ("ERROR", "字段错误 / ERROR", "#E11D48"),
        ("REVIEW", "待消歧复核 / REVIEW", "#BE123C"),
        ("CHECK_FAILED", "检索失败 / CHECK_FAILED", "#7F1D1D"),
        ("PARSE_ERROR", "解析失败 / PARSE_ERROR", "#991B1B"),
        ("CANCELLED", "已取消 / CANCELLED", "#71717A"),
        ("UNSUPPORTED", "类型不支持 / UNSUPPORTED", "#A1A1AA"),
    ];

    let mut bar_rows_html = String::new();
    for (code, label, color) in status_order {
        let cnt = snap
            .overview
            .counts
            .primary_status_counts
            .get(code)
            .copied()
            .unwrap_or(0);
        if cnt == 0 && matches!(code, "CANCELLED" | "UNSUPPORTED" | "CHECK_FAILED") {
            continue;
        }
        let pct = if snap.exported_entries_count == 0 {
            0.0
        } else {
            (cnt as f64 * 100.0) / (denom as f64)
        };
        bar_rows_html.push_str(&format!(
            r#"<div class="bar-row">
                <div class="bar-label">{}</div>
                <div class="bar-track"><div class="bar-fill" style="width:{:.1}%;background:{};"></div></div>
                <div class="bar-num">{} ({:.1}%)</div>
               </div>"#,
            html_escape(label),
            pct.min(100.0),
            color,
            cnt,
            pct
        ));
    }

    // Stackable overlay tags table
    let mut tags_html = String::new();
    for (tag, cnt) in &snap.overview.counts.tag_counts {
        tags_html.push_str(&format!(
            r#"<span class="tag-pill"><strong>{}</strong>: {}</span>"#,
            html_escape(tag),
            cnt
        ));
    }
    if tags_html.is_empty() {
        tags_html.push_str(r#"<span class="muted">无叠加问题标签 / No issue tags</span>"#);
    }

    // Provider summary table
    let mut providers_rows = String::new();
    for (prov, st) in &snap.provider_summary {
        let state_txt = if st.effective {
            if en { "Active" } else { "已启用并查询" }
        } else if let Some(rsn) = &st.skip_reason {
            rsn.as_str()
        } else if en {
            "Disabled"
        } else {
            "未启用"
        };
        providers_rows.push_str(&format!(
            r#"<tr>
                <td class="mono">{}</td>
                <td>{}</td>
                <td class="num">{}</td>
                <td class="num">{}</td>
                <td class="num">{}</td>
                <td class="num">{}</td>
                <td class="num">{}</td>
                <td class="num">{}</td>
               </tr>"#,
            html_escape(prov),
            html_escape(state_txt),
            st.total_requests,
            st.ok_count,
            st.no_match_count,
            st.error_count,
            st.cache_hit_count,
            st.affected_entries
        ));
    }

    // Pending review & resolved conflicts summary
    let mut pending_rows = String::new();
    let mut resolved_rows = String::new();
    for e in &snap.entries {
        if matches!(e.review_state, ReviewState::Pending | ReviewState::Deferred) {
            pending_rows.push_str(&format!(
                r##"<tr>
                    <td class="mono"><a href="#entry-{ord}">#{ord} {key}</a></td>
                    <td>{st:?}</td>
                    <td>{rev:?}</td>
                    <td>{rsn}</td>
                   </tr>"##,
                ord = e.ordinal,
                key = html_escape(&e.bibkey),
                st = e.primary_status,
                rev = e.review_state,
                rsn = html_escape(&e.reason_codes.join(", "))
            ));
        }
        for c in &e.conflicts {
            if c.state != ConflictState::Open {
                resolved_rows.push_str(&format!(
                    r##"<tr id="conflict-{cid}">
                        <td class="mono"><a href="#entry-{ord}">#{ord} {key}</a></td>
                        <td class="mono">{ctype}</td>
                        <td class="mono">{fld}</td>
                        <td>{st:?}</td>
                        <td>{sel}</td>
                        <td>{rsn}</td>
                       </tr>"##,
                    cid = html_escape(&c.conflict_id),
                    ord = e.ordinal,
                    key = html_escape(&e.bibkey),
                    ctype = html_escape(&c.conflict_type),
                    fld = html_escape(&c.field),
                    st = c.state,
                    sel = html_escape(c.selected_value.as_deref().unwrap_or("—")),
                    rsn = html_escape(&c.reason)
                ));
            }
        }
    }

    // Duplicate groups summary
    let mut dup_rows = String::new();
    for dg in &snap.duplicate_groups {
        let members_str = dg
            .members
            .iter()
            .map(|m| format!("#{} `{}`", m.ordinal, m.bibkey))
            .collect::<Vec<_>>()
            .join(", ");
        dup_rows.push_str(&format!(
            r#"<tr>
                <td class="mono">{:?}</td>
                <td>{}</td>
                <td class="mono">{}</td>
                <td class="mono">{}</td>
                <td>{:?}</td>
               </tr>"#,
            dg.group_kind,
            html_escape(&dg.basis),
            html_escape(&members_str),
            html_escape(dg.recommended_keep_entry_id.as_deref().unwrap_or("—")),
            dg.review_state
        ));
    }

    // Entry-by-entry full blocks
    let mut entries_html = String::new();
    for e in &snap.entries {
        let title_disp = e
            .normalized_fields
            .get("title")
            .cloned()
            .unwrap_or_else(|| "(无标题或解析失败 / No Title or Parse Error)".to_string());
        let author_disp = e
            .normalized_fields
            .get("author")
            .cloned()
            .unwrap_or_else(|| "—".to_string());

        let mut field_rows = String::new();
        for f in &e.fields {
            field_rows.push_str(&format!(
                r#"<tr>
                    <td class="mono">{fld}</td>
                    <td class="wrap">{raw}</td>
                    <td class="wrap">{cref}</td>
                    <td class="wrap">{pref}</td>
                    <td class="mono status-{st:?}">{st:?}</td>
                    <td class="wrap">{rsn} <span class="mono muted">[{evs}]</span></td>
                   </tr>"#,
                fld = html_escape(&f.field),
                raw = html_escape(f.raw.as_deref().unwrap_or("—")),
                cref = html_escape(f.reference_value.as_deref().unwrap_or("—")),
                pref = html_escape(f.preferred_value.as_deref().unwrap_or("—")),
                st = f.status,
                rsn = html_escape(&f.reason),
                evs = html_escape(&f.evidence_ids.join(","))
            ));
        }
        if field_rows.is_empty() {
            field_rows.push_str(&format!(
                r#"<tr><td colspan="6" class="muted">{}</td></tr>"#,
                html_escape(&e.parse_errors.join("; "))
            ));
        }

        // Conflicts inside entry (never exporting only recommended value when OPEN!)
        let mut conflict_box = String::new();
        for c in &e.conflicts {
            let alts_html = c
                .alternatives
                .iter()
                .map(|a| {
                    format!(
                        "<li><strong>{}</strong> [version: <code>{}</code>, evidence: <code>{}</code>] {}</li>",
                        html_escape(&a.value),
                        html_escape(a.version_id.as_deref().unwrap_or("—")),
                        html_escape(&a.evidence_id),
                        html_escape(a.label.as_deref().unwrap_or(""))
                    )
                })
                .collect::<Vec<_>>()
                .join("");
            conflict_box.push_str(&format!(
                r#"<div class="conflict-card">
                    <div class="conflict-hdr">
                      <span class="mono">{ctype}</span> · 字段/Field: <code>{fld}</code> · 状态/State: <strong>{st:?}</strong> · 选定值/Selected: <code>{sel}</code> · 规则/Rule: <code>{rule}</code>
                    </div>
                    <div class="conflict-reason">{rsn}</div>
                    <ul class="conflict-alts">{alts}</ul>
                   </div>"#,
                ctype = html_escape(&c.conflict_type),
                fld = html_escape(&c.field),
                st = c.state,
                sel = html_escape(c.selected_value.as_deref().unwrap_or("NULL (未决留空)")),
                rule = html_escape(&c.rule_id),
                rsn = html_escape(&c.reason),
                alts = alts_html
            ));
        }

        // Evidence URLs (full clickable & copyable URLs, never truncated!)
        let mut ev_rows = String::new();
        if e.evidence.is_empty() {
            let why = if !e.parse_ok {
                "条目语法解析失败，未发起检索 / Entry failed parsing"
            } else if e.existence == ExistenceStatus::NotChecked {
                "未启用在线检索来源且本地索引无记录 / Not checked (sources disabled or offline)"
            } else {
                "未找到可核验链接 / No verifiable link found"
            };
            ev_rows.push_str(&format!(r#"<div class="muted">{}</div>"#, html_escape(why)));
        } else {
            for ev in &e.evidence {
                let url_html = match ev.record_url.as_deref().and_then(sanitize_report_record_url) {
                    Some(u) => format!(
                        r#"<a href="{u_esc}" target="_blank" rel="noopener noreferrer" class="url-full">{u_esc}</a>"#,
                        u_esc = html_escape(&u)
                    ),
                    None => "<span>未找到可核验链接 / No verifiable link found</span>".to_string(),
                };
                ev_rows.push_str(&format!(
                    r#"<div class="ev-item">
                        <span class="mono">[{eid}] {prov} ({role:?} · {lstate:?})</span> · {at} · {url}
                       </div>"#,
                    eid = html_escape(&ev.evidence_id),
                    prov = html_escape(&ev.provider),
                    role = ev.source_role,
                    lstate = ev.link_state,
                    at = html_escape(&ev.retrieved_at),
                    url = url_html
                ));
            }
        }

        let block_class = if e.fields.len() <= 8 && e.conflicts.is_empty() {
            "entry-card short-entry"
        } else {
            "entry-card"
        };

        entries_html.push_str(&format!(
            r#"<article class="{bcls}" id="entry-{ord}" data-status="{pst:?}" data-bibkey="{key_lc}">
                <div class="entry-head">
                  <div>
                    <span class="entry-ord">#{ord}</span>
                    <span class="entry-key mono">{key}</span>
                    <span class="entry-lines mono">L{l1}–L{l2} · @{etype}</span>
                    {basis_badge}
                  </div>
                  <div class="entry-badges">
                    <span class="badge badge-{pst:?}">{pst:?}</span>
                    <span class="badge-outline">存在性: {ex:?}</span>
                    <span class="badge-outline">覆盖: {cov:?}</span>
                    <span class="badge-outline">复核: {rev:?}</span>
                  </div>
                </div>
                <div class="entry-title">{title}</div>
                <div class="entry-authors">{authors}</div>
                <div class="version-strip mono">
                  <span>所引/Cited: <strong>{cv}</strong></span>
                  <span>正式/Formal: <strong>{fv}</strong></span>
                  <span>最新/Latest: <strong>{lv}</strong></span>
                  <span>推荐/Preferred: <strong>{pv}</strong></span>
                  <span>人工选择/Human: <strong>{hv}</strong></span>
                </div>
                <table class="swiss-table field-table">
                  <thead>
                    <tr>
                      <th style="width:11%">字段 / Field</th>
                      <th style="width:21%">输入值 / Input</th>
                      <th style="width:21%">所引核验值 / Cited Ref</th>
                      <th style="width:18%">推荐版值 / Preferred</th>
                      <th style="width:11%">结论 / Status</th>
                      <th style="width:18%">理由与证据 / Evidence</th>
                    </tr>
                  </thead>
                  <tbody>{frows}</tbody>
                </table>
                {cbox}
                <div class="ev-box">{evrows}</div>
               </article>"#,
            bcls = block_class,
            ord = e.ordinal,
            key = html_escape(&e.bibkey),
            key_lc = html_escape(&e.bibkey.to_lowercase()),
            l1 = e.start_line,
            l2 = e.end_line,
            etype = html_escape(&e.raw_entry_type),
            basis_badge = if e.basis_changed {
                r#"<span class="badge badge-ERROR">依据已变化 / Evidence Changed</span>"#
            } else {
                ""
            },
            pst = e.primary_status,
            ex = e.existence,
            cov = e.coverage,
            rev = e.review_state,
            title = html_escape(&title_disp),
            authors = html_escape(&author_disp),
            cv = html_escape(e.cited_version_id.as_deref().unwrap_or("—")),
            fv = html_escape(e.formal_version_id.as_deref().unwrap_or("—")),
            lv = html_escape(e.latest_version_id.as_deref().unwrap_or("—")),
            pv = html_escape(e.preferred_version_id.as_deref().unwrap_or("—")),
            hv = html_escape(e.human_choice_id.as_deref().unwrap_or("— (未选)")),
            frows = field_rows,
            cbox = conflict_box,
            evrows = ev_rows
        ));
    }

    // Human decision audit log
    let mut decisions_rows = String::new();
    for d in &snap.decisions {
        decisions_rows.push_str(&format!(
            r#"<tr>
                <td class="mono">r{rev}</td>
                <td class="mono">{at}</td>
                <td class="mono">{tgt}</td>
                <td class="mono">{act}{undone}</td>
                <td class="wrap">{sel}</td>
                <td class="wrap">{rat}</td>
               </tr>"#,
            rev = d.revision,
            at = html_escape(&d.created_at),
            tgt = html_escape(&d.target_id),
            act = html_escape(&d.action),
            undone = if d.undone { " (已撤销/UNDONE)" } else { "" },
            sel = html_escape(d.selected_value.as_deref().unwrap_or("—")),
            rat = html_escape(d.rationale.as_deref().unwrap_or("—"))
        ));
    }

    let partial_banner = if snap.is_partial {
        r#"<div class="partial-banner">部分结果 / PARTIAL RESULT — 导出时核验任务尚未全部完成，未完成条目保留当前阶段状态</div>"#
    } else {
        ""
    };

    let scope_banner = if snap.scope == "FILTERED" {
        format!(
            r#"<div class="scope-banner">筛选范围导出 / Filtered Export · 全量文献分母: <strong>{}</strong> 条 · 本次导出统计分母: <strong>{}</strong> 条 · 条件: {}</div>"#,
            snap.full_total_entries,
            snap.exported_entries_count,
            html_escape(snap.filter_description.as_deref().unwrap_or("Custom Filter"))
        )
    } else {
        format!(
            r#"<div class="scope-banner">全量导出 / Full Export · 统计分母: <strong>{}</strong> 条（扫描顶层块 {}，指令 {}，论文 {}，其他 {}，解析失败 {}）</div>"#,
            snap.exported_entries_count,
            snap.overview.counts.scanned_blocks,
            snap.overview.counts.directive_count,
            snap.overview.counts.paper_count,
            snap.overview.counts.other_resource_count,
            snap.overview.counts.parse_error_count
        )
    };

    let toolbar_html = if for_pdf_print {
        ""
    } else {
        r#"<div class="no-print filter-bar">
            <input id="qInput" type="search" placeholder="筛选 BibKey / 标题 / 作者 (Filter entries)..." oninput="filterEntries()" />
            <select id="stSelect" onchange="filterEntries()">
              <option value="">全部主状态 / All Primary Statuses</option>
              <option value="REVIEW">REVIEW (待消歧)</option>
              <option value="ERROR">ERROR (字段错误)</option>
              <option value="INCOMPLETE">INCOMPLETE (信息不全)</option>
              <option value="UPDATE_AVAILABLE">UPDATE_AVAILABLE (建议更新)</option>
              <option value="UNVERIFIED">UNVERIFIED (未核实)</option>
              <option value="PARSE_ERROR">PARSE_ERROR (解析失败)</option>
              <option value="PASS">PASS (通过)</option>
            </select>
            <button onclick="window.print()">打印 / Print</button>
           </div>"#
    };

    let embedded_json = safe_json_for_html_script(snap)?;

    let html = format!(
        r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>BibTrace 参考文献核验报告</title>
<style>
  @page {{
    size: A4 portrait;
    margin: 14mm 12mm 16mm 12mm;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    padding: 24px;
    font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", "Noto Sans CJK SC", "Helvetica Neue", Arial, sans-serif;
    font-size: 11px;
    line-height: 1.5;
    color: #111318;
    background: #FFFFFF;
  }}
  .container {{ max-width: 1020px; margin: 0 auto; }}
  .report-header {{
    display: flex;
    justify-content: space-between;
    align-items: flex-end;
    border-bottom: 2px solid #111318;
    padding-bottom: 12px;
    margin-bottom: 16px;
  }}
  .brand-row {{ display: flex; align-items: center; gap: 10px; }}
  h1 {{ font-size: 20px; font-weight: 800; letter-spacing: -0.02em; margin: 0; }}
  h2 {{
    font-size: 13px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    border-bottom: 1px solid #111318;
    padding-bottom: 4px;
    margin: 20px 0 10px 0;
  }}
  .mono {{ font-family: "JetBrains Mono", SFMono-Regular, Menlo, Consolas, monospace; font-variant-numeric: tabular-nums; }}
  .num {{ text-align: right; font-variant-numeric: tabular-nums; }}
  .muted {{ color: #52525B; }}
  .wrap {{ word-break: break-word; overflow-wrap: anywhere; }}
  .url-full {{ word-break: break-all; color: #111318; text-decoration: underline; }}
  .partial-banner {{
    background: #FEF2F2;
    border: 1.5px solid #E11D48;
    color: #9F1239;
    font-weight: 700;
    padding: 8px 12px;
    margin-bottom: 10px;
  }}
  .scope-banner {{
    background: #F4F4F5;
    border-left: 3px solid #111318;
    padding: 6px 10px;
    margin-bottom: 14px;
  }}
  .kpi-grid {{
    display: grid;
    grid-template-columns: repeat(6, 1fr);
    border: 1px solid #111318;
    margin-bottom: 14px;
  }}
  .kpi-cell {{
    padding: 8px 10px;
    border-right: 1px solid #E4E4E7;
  }}
  .kpi-cell:last-child {{ border-right: none; }}
  .kpi-label {{ font-size: 10px; color: #52525B; }}
  .kpi-val {{ font-size: 16px; font-weight: 800; font-variant-numeric: tabular-nums; margin-top: 2px; }}
  .bar-chart {{ border: 1px solid #E4E4E7; padding: 10px 12px; margin-bottom: 10px; }}
  .bar-row {{ display: flex; align-items: center; gap: 8px; margin: 4px 0; }}
  .bar-label {{ width: 210px; font-size: 10.5px; font-weight: 600; }}
  .bar-track {{ flex: 1; height: 10px; background: #F4F4F5; border: 1px solid #D4D4D8; }}
  .bar-fill {{ height: 100%; }}
  .bar-num {{ width: 95px; text-align: right; font-family: monospace; font-size: 10.5px; }}
  .tag-pill {{
    display: inline-block;
    border: 1px solid #D4D4D8;
    padding: 2px 7px;
    margin: 2px 4px 2px 0;
    font-size: 10px;
  }}
  table.swiss-table {{
    width: 100%;
    border-collapse: collapse;
    margin-bottom: 12px;
    table-layout: fixed;
  }}
  table.swiss-table thead {{ display: table-header-group; }}
  table.swiss-table th, table.swiss-table td {{
    border: 1px solid #D4D4D8;
    padding: 5px 6px;
    text-align: left;
    vertical-align: top;
    font-size: 10px;
  }}
  table.swiss-table th {{ background: #F4F4F5; font-weight: 700; }}
  .entry-card {{
    border: 1px solid #111318;
    padding: 10px 12px;
    margin-bottom: 12px;
    background: #FFFFFF;
  }}
  .short-entry {{ break-inside: avoid; page-break-inside: avoid; }}
  .entry-head {{
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    border-bottom: 1px solid #E4E4E7;
    padding-bottom: 5px;
    margin-bottom: 6px;
  }}
  .entry-ord {{ font-weight: 800; margin-right: 6px; }}
  .entry-key {{ font-weight: 700; font-size: 12px; margin-right: 8px; }}
  .entry-lines {{ font-size: 10px; color: #52525B; }}
  .entry-title {{ font-size: 12.5px; font-weight: 700; margin-bottom: 2px; word-break: break-word; }}
  .entry-authors {{ font-size: 10.5px; color: #3F3F46; margin-bottom: 6px; word-break: break-word; }}
  .version-strip {{
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
    background: #FAFAFA;
    border: 1px solid #E4E4E7;
    padding: 4px 8px;
    font-size: 10px;
    margin-bottom: 8px;
  }}
  .badge {{
    display: inline-block;
    padding: 1px 6px;
    font-size: 9.5px;
    font-weight: 700;
    border: 1px solid #111318;
    background: #111318;
    color: #FFFFFF;
  }}
  .badge-ERROR, .badge-REVIEW, .badge-PARSE_ERROR {{ background: #E11D48; border-color: #E11D48; }}
  .badge-PASS {{ background: #FFFFFF; color: #111318; }}
  .badge-outline {{
    display: inline-block;
    padding: 1px 6px;
    font-size: 9.5px;
    border: 1px solid #A1A1AA;
    color: #27272A;
  }}
  .status-Incorrect, .status-MissingCore, .status-Disputed {{ color: #BE123C; font-weight: 700; }}
  .conflict-card {{
    border-left: 3px solid #E11D48;
    background: #FFF1F2;
    padding: 6px 8px;
    margin-bottom: 8px;
    font-size: 10px;
  }}
  .conflict-hdr {{ font-weight: 600; margin-bottom: 2px; }}
  .conflict-alts {{ margin: 4px 0 0 16px; padding: 0; }}
  .ev-box {{ font-size: 9.5px; border-top: 1px dashed #D4D4D8; padding-top: 5px; }}
  .ev-item {{ margin: 2px 0; }}
  .filter-bar {{
    display: flex;
    gap: 8px;
    margin-bottom: 14px;
    padding: 8px;
    background: #F4F4F5;
    border: 1px solid #D4D4D8;
  }}
  .filter-bar input, .filter-bar select, .filter-bar button {{
    font-size: 11px;
    padding: 5px 8px;
    border: 1px solid #111318;
    background: #FFFFFF;
  }}
  .filter-bar input {{ flex: 1; }}
  @media print {{
    body {{ padding: 0; }}
    .no-print {{ display: none !important; }}
  }}
</style>
</head>
<body>
<div class="container">
  {partial_banner}
  <header class="report-header">
    <div class="brand-row">
      <svg width="28" height="22" viewBox="160 250 704 500">
        <path d="M 248 522 A 272 272 0 0 1 446 324" fill="none" stroke="#111318" stroke-width="38" stroke-linecap="round"/>
        <path d="M 578 324 A 272 272 0 0 1 776 522" fill="none" stroke="#111318" stroke-width="38" stroke-linecap="round"/>
        <line x1="222" y1="392" x2="222" y2="588" stroke="#111318" stroke-width="68"/>
        <circle cx="324" cy="588" r="102" fill="none" stroke="#111318" stroke-width="68"/>
        <line x1="512" y1="436" x2="512" y2="724" stroke="#111318" stroke-width="68"/>
        <line x1="598" y1="392" x2="598" y2="588" stroke="#111318" stroke-width="68"/>
        <circle cx="700" cy="588" r="102" fill="none" stroke="#111318" stroke-width="68"/>
        <circle cx="512" cy="316" r="46" fill="#E11D48"/>
      </svg>
      <div>
        <h1>BibTrace 参考文献核验报告</h1>
        <div class="muted mono">File: {fname} · SHA256: {sha_short} · Revision: r{rev}</div>
      </div>
    </div>
    <div class="mono" style="text-align:right;font-size:10px;">
      <div>Exported: {exp_at}</div>
      <div>App v{app_v} · Rules v{rules_v} · Status: <strong>{run_st}</strong></div>
    </div>
  </header>

  {scope_banner}
  {toolbar_html}

  <h2>1. 汇总统计 / Summary Statistics</h2>
  <div class="kpi-grid">
    <div class="kpi-cell"><div class="kpi-label">文献总数 / Total</div><div class="kpi-val">{total}</div></div>
    <div class="kpi-cell"><div class="kpi-label">确认存在 / Confirmed</div><div class="kpi-val">{confirmed}</div></div>
    <div class="kpi-cell"><div class="kpi-label">未核实 / Unverified</div><div class="kpi-val">{unverified}</div></div>
    <div class="kpi-cell"><div class="kpi-label">错误或核心缺失 / Errors</div><div class="kpi-val">{errmiss}</div></div>
    <div class="kpi-cell"><div class="kpi-label">待人工复核 / Pending</div><div class="kpi-val">{pending}</div></div>
    <div class="kpi-cell"><div class="kpi-label">同版重复(组/条/可减)</div><div class="kpi-val">{dg}/{de}/{dr}</div></div>
  </div>

  <div class="bar-chart">
    <div style="font-weight:700;margin-bottom:6px;">互斥主状态分布 / Mutually Exclusive Primary Statuses (N = {total})</div>
    {bar_rows}
  </div>
  <div style="margin-bottom:12px;"><strong>可叠加问题标签 / Overlay Issue Tags:</strong> {tags_html}</div>

  <h2>2. 检索来源与覆盖 / Providers & Coverage</h2>
  <table class="swiss-table">
    <thead>
      <tr>
        <th style="width:16%">来源 / Provider</th>
        <th style="width:24%">状态与降级原因 / State</th>
        <th style="width:10%" class="num">请求数</th>
        <th style="width:10%" class="num">命中</th>
        <th style="width:10%" class="num">无记录</th>
        <th style="width:10%" class="num">异常</th>
        <th style="width:10%" class="num">缓存</th>
        <th style="width:10%" class="num">涉及条目</th>
      </tr>
    </thead>
    <tbody>{prov_rows}</tbody>
  </table>

  <h2>3. 待人工复核与重复文献 / Pending Reviews & Duplicates</h2>
  <table class="swiss-table">
    <thead>
      <tr>
        <th style="width:22%">条目 / Entry</th>
        <th style="width:16%">主状态 / Status</th>
        <th style="width:16%">复核状态 / Review</th>
        <th style="width:46%">触发原因 / Trigger Reasons</th>
      </tr>
    </thead>
    <tbody>{pend_rows}</tbody>
  </table>

  <table class="swiss-table">
    <thead>
      <tr>
        <th style="width:18%">重复类型 / Kind</th>
        <th style="width:32%">判定依据 / Basis</th>
        <th style="width:24%">成员 / Members</th>
        <th style="width:14%">建议保留 / Keep</th>
        <th style="width:12%">复核状态</th>
      </tr>
    </thead>
    <tbody>{dup_rows}</tbody>
  </table>

  <h2>4. 已解决冲突清单 / Resolved Conflicts</h2>
  <table class="swiss-table">
    <thead>
      <tr>
        <th style="width:18%">条目 / Entry</th>
        <th style="width:18%">冲突类型 / Type</th>
        <th style="width:12%">字段 / Field</th>
        <th style="width:14%">状态 / State</th>
        <th style="width:16%">采信值 / Selected</th>
        <th style="width:22%">裁决依据 / Rationale</th>
      </tr>
    </thead>
    <tbody>{res_rows}</tbody>
  </table>

  <h2>5. 逐条核验明细与证据 / Entry-by-Entry Verification & Provenance</h2>
  <div id="entriesContainer">
    {entries_html}
  </div>

  <h2>6. 人工决策轨迹 / Human Decision Audit Trail</h2>
  <table class="swiss-table">
    <thead>
      <tr>
        <th style="width:8%">修订</th>
        <th style="width:18%">时间 / Timestamp</th>
        <th style="width:18%">对象 / Target</th>
        <th style="width:18%">动作 / Action</th>
        <th style="width:18%">选定值 / Value</th>
        <th style="width:20%">理由 / Rationale</th>
      </tr>
    </thead>
    <tbody>{dec_rows}</tbody>
  </table>
</div>
<script id="bibtrace-snapshot-data" type="application/json">{embedded_json}</script>
<script>
function filterEntries() {{
  var q = (document.getElementById('qInput')?.value || '').toLowerCase();
  var st = document.getElementById('stSelect')?.value || '';
  var cards = document.querySelectorAll('#entriesContainer .entry-card');
  for (var i = 0; i < cards.length; i++) {{
    var c = cards[i];
    var matchSt = !st || (c.getAttribute('data-status') || '').toUpperCase() === st.replace('_','').toUpperCase() || c.innerHTML.indexOf('badge-' + st) !== -1;
    var matchQ = !q || c.textContent.toLowerCase().indexOf(q) !== -1;
    c.style.display = (matchSt && matchQ) ? '' : 'none';
  }}
}}
</script>
</body>
</html>"##,
        partial_banner = partial_banner,
        fname = html_escape(&snap.overview.file_name),
        sha_short = html_escape(&snap.overview.file_sha256.chars().take(12).collect::<String>()),
        rev = snap.overview.revision,
        exp_at = html_escape(&snap.exported_at),
        app_v = html_escape(&snap.overview.app_version),
        rules_v = html_escape(&snap.overview.rules_version),
        run_st = html_escape(&snap.overview.status),
        scope_banner = scope_banner,
        toolbar_html = toolbar_html,
        total = snap.exported_entries_count,
        confirmed = confirmed_cnt,
        unverified = unverified_cnt,
        errmiss = error_or_missing_cnt,
        pending = snap.overview.counts.pending_review_entries,
        dg = snap.overview.counts.same_version_dup_groups,
        de = snap.overview.counts.same_version_dup_entries,
        dr = snap.overview.counts.reducible_entries,
        bar_rows = bar_rows_html,
        tags_html = tags_html,
        prov_rows = if providers_rows.is_empty() {
            r#"<tr><td colspan="8" class="muted">尚未发起外部来源检索 / No provider attempts recorded</td></tr>"#.to_string()
        } else {
            providers_rows
        },
        pend_rows = if pending_rows.is_empty() {
            r#"<tr><td colspan="4" class="muted">无待人工复核项目 / No pending review items</td></tr>"#.to_string()
        } else {
            pending_rows
        },
        dup_rows = if dup_rows.is_empty() {
            r#"<tr><td colspan="5" class="muted">未检出重复文献或重复 BibKey / No duplicates detected</td></tr>"#.to_string()
        } else {
            dup_rows
        },
        res_rows = if resolved_rows.is_empty() {
            r#"<tr><td colspan="6" class="muted">无已解决冲突记录 / No resolved conflicts</td></tr>"#.to_string()
        } else {
            resolved_rows
        },
        entries_html = entries_html,
        dec_rows = if decisions_rows.is_empty() {
            r#"<tr><td colspan="6" class="muted">暂无人工干预记录 / No human decisions recorded</td></tr>"#.to_string()
        } else {
            decisions_rows
        },
        embedded_json = embedded_json,
    );

    Ok(html)
}

/// Selects the single best clickable authoritative URL for an entry (`https://doi.org/...` preferred,
/// followed by version `canonical_url`, followed by verified `evidence.record_url`).
fn best_entry_clickable_url(e: &EntryVerificationResult) -> Option<String> {
    let target_vid = e
        .human_choice_id
        .as_deref()
        .or(e.cited_version_id.as_deref())
        .or(e.preferred_version_id.as_deref());
    if let Some(vid) = target_vid {
        if let Some(v) = e.versions.iter().find(|x| x.version_id == vid) {
            if let Some(d) = &v.doi {
                return Some(format!("https://doi.org/{}", d));
            }
            if let Some(cu) = v.canonical_url.as_deref().and_then(sanitize_report_record_url) {
                return Some(cu);
            }
        }
    }
    for v in &e.versions {
        if let Some(d) = &v.doi {
            return Some(format!("https://doi.org/{}", d));
        }
        if let Some(cu) = v.canonical_url.as_deref().and_then(sanitize_report_record_url) {
            return Some(cu);
        }
    }
    for ev in &e.evidence {
        if let Some(ru) = ev.record_url.as_deref().and_then(sanitize_report_record_url) {
            return Some(ru);
        }
    }
    None
}

/// Returns `(formal_label, formal_url)` when an entry has a recommended formal publication upgrade.
fn formal_upgrade_target(e: &EntryVerificationResult) -> Option<(String, String)> {
    let pref_id = e.preferred_version_id.as_deref().or(e.formal_version_id.as_deref())?;
    if Some(pref_id) == e.cited_version_id.as_deref() {
        return None;
    }
    let fv = e.versions.iter().find(|x| x.version_id == pref_id)?;
    let url = fv
        .doi
        .as_ref()
        .map(|d| format!("https://doi.org/{}", d))
        .or_else(|| fv.canonical_url.as_deref().and_then(sanitize_report_record_url))
        .unwrap_or_default();
    Some((fv.label.clone(), url))
}

fn entry_display_title(e: &EntryVerificationResult, en: bool) -> String {
    e.normalized_fields
        .get("title")
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .or_else(|| e.raw_fields.get("title").map(|r| strip_outer_protective_braces(r)))
        .or_else(|| e.versions.first().map(|v| v.title.clone()))
        .unwrap_or_else(|| {
            if en {
                "(Untitled or Parse Error)".to_string()
            } else {
                "(无标题或语法损坏)".to_string()
            }
        })
}

fn entry_is_duplicate(e: &EntryVerificationResult) -> bool {
    e.tags.iter().any(|t| t == "DUPLICATE_ENTRY")
        || e.recommended_actions.iter().any(|a| a.contains("重复引用"))
}

fn entry_issue_badge_label(e: &EntryVerificationResult, en: bool) -> &'static str {
    match e.eval_bucket {
        EvaluationBucket::Pass => {
            if en { "PASS" } else { "通过" }
        }
        EvaluationBucket::FieldIssue => {
            if en { "FIELD ISSUE" } else { "关键字段错误/缺失" }
        }
        EvaluationBucket::FormalUpgrade => {
            if en {
                "FORMAL UPGRADE"
            } else {
                "可升级正式版"
            }
        }
        EvaluationBucket::Duplicate => {
            if en {
                "DUPLICATE"
            } else {
                "重复引用"
            }
        }
        EvaluationBucket::Ambiguous => {
            if en { "AMBIGUOUS" } else { "待人工消歧" }
        }
        EvaluationBucket::NotFound => {
            if en { "UNFOUND / NOT INDEXED" } else { "暂未检出出处" }
        }
        EvaluationBucket::SystemError => {
            if en { "PARSE / NET ERROR" } else { "解析或网络异常" }
        }
    }
}

/// Collects concise, human-readable problem bullet lines for a non-passing entry (omitting all matching fields!),
/// strictly honoring the requested export language (`en = true` -> pure academic English, `en = false` -> Chinese).
fn collect_entry_problem_lines(
    e: &EntryVerificationResult,
    en: bool,
) -> Vec<(String, Option<String>)> {
    let mut bullets: Vec<(String, Option<String>)> = Vec::new();

    if !e.parse_ok {
        for pe in &e.parse_errors {
            if en {
                let has_cjk = pe.chars().any(is_cjk_glyph);
                if has_cjk {
                    bullets.push((
                        "BibTeX syntax error: malformed braces, delimiters, or entry structure".to_string(),
                        None,
                    ));
                } else {
                    bullets.push((format!("BibTeX syntax error: {}", pe), None));
                }
            } else {
                bullets.push((format!("BibTeX 语法错误: {}", pe), None));
            }
        }
    }

    for f in &e.fields {
        match f.status {
            FieldStatus::MissingCore => {
                let msg = match &f.reference_value {
                    Some(rv) if !rv.is_empty() => {
                        if en {
                            format!("Missing required field `{}` -> suggested: {}", f.field, rv)
                        } else {
                            format!("缺少必填字段 `{}` -> 建议补充: {}", f.field, rv)
                        }
                    }
                    _ => {
                        if en {
                            format!("Missing required field `{}`", f.field)
                        } else {
                            format!("缺少必填字段 `{}`", f.field)
                        }
                    }
                };
                bullets.push((msg, None));
            }
            FieldStatus::Incorrect => {
                let in_v = f
                    .raw
                    .as_deref()
                    .map(strip_outer_protective_braces)
                    .unwrap_or_else(|| "—".to_string());
                let ref_v = f.reference_value.as_deref().unwrap_or("—");
                let msg = if en {
                    format!(
                        "Field `{}` mismatch: input \"{}\" -> verified \"{}\"",
                        f.field, in_v, ref_v
                    )
                } else {
                    format!("字段 `{}` 不符: 当前 \"{}\" -> 核实应为 \"{}\"", f.field, in_v, ref_v)
                };
                bullets.push((msg, None));
            }
            FieldStatus::Disputed => {
                let ref_v = f.reference_value.as_deref().unwrap_or(if en {
                    "conflicting authoritative records"
                } else {
                    "多源记录不一致"
                });
                let msg = if en {
                    format!("Multi-source disagreement on `{}`: {}", f.field, ref_v)
                } else {
                    format!("字段 `{}` 多源记录存在争议: {}", f.field, ref_v)
                };
                bullets.push((msg, None));
            }
            _ => {}
        }
    }

    if let Some((flabel, furl)) = formal_upgrade_target(e) {
        let link_opt = if furl.is_empty() { None } else { Some(furl.clone()) };
        let line = if en {
            if furl.is_empty() {
                format!("Formal publication available: verified formal edition ({})", flabel)
            } else {
                format!("Formal publication available: {} -> {}", flabel, furl)
            }
        } else if furl.is_empty() {
            format!("可升级正式版: 已查获正式出版记录 ({})", flabel)
        } else {
            format!("可升级正式版: {} -> {}", flabel, furl)
        };
        bullets.push((line, link_opt));
    }

    let mut added_dup = false;
    for act in &e.recommended_actions {
        if act.contains("重复引用") || act.to_ascii_lowercase().contains("duplicate") {
            added_dup = true;
            if en {
                if let Some(after_with) = act.split("与 ").nth(1) {
                    let peers_raw = after_with.split(" 指向").next().unwrap_or(after_with);
                    let peers_en = peers_raw.replace('、', ", ");
                    bullets.push((
                        format!("Duplicate citation in file: points to the same edition as {}", peers_en),
                        None,
                    ));
                } else {
                    bullets.push((
                        "Duplicate citation within the same .bib file (consolidate duplicate BibKeys)".to_string(),
                        None,
                    ));
                }
            } else {
                bullets.push((act.clone(), None));
            }
        }
    }
    if !added_dup && entry_is_duplicate(e) {
        bullets.push((
            if en {
                "Duplicate citation within the same .bib file (consolidate duplicate BibKeys)".to_string()
            } else {
                "文件内重复引用：与同文件其他条目指向同一文献版本".to_string()
            },
            None,
        ));
    }

    if e.eval_bucket == EvaluationBucket::NotFound && bullets.is_empty() {
        bullets.push((
            if en {
                "Not indexed or not retrieved across configured scholarly databases and Round-2 live web search (kept for human confirmation).".to_string()
            } else {
                "当前开放学术库与第 2 轮联网搜索暂未检出出处，留待人工确认是否保留或删除。".to_string()
            },
            None,
        ));
    } else if e.eval_bucket == EvaluationBucket::Ambiguous && bullets.is_empty() {
        if en {
            bullets.push((
                "Multiple candidate editions matched with close similarity; human review recommended.".to_string(),
                None,
            ));
        } else if let Some(cf) = e.conflicts.first() {
            bullets.push((format!("待人工确认: {}", cf.reason), None));
        } else {
            bullets.push(("存在多个近似候选版本，需人工确认。".to_string(), None));
        }
    } else if e.eval_bucket == EvaluationBucket::SystemError && bullets.is_empty() {
        bullets.push((
            if en {
                "Verification incomplete due to syntax error, network failure, or offline-only mode.".to_string()
            } else {
                "因语法异常、网络请求失败或纯本地离线模式，未能完成核验。".to_string()
            },
            None,
        ));
    }

    if let Some(errata_line) = describe_entry_errata_process(e, en) {
        bullets.push((errata_line, None));
    } else if e.eval_bucket != EvaluationBucket::Pass {
        bullets.push((
            if en {
                "Stage-3 Errata: Pending human action (kept unchanged in exported .bib)".to_string()
            } else {
                "人工勘误记录：未作改动（导出 .bib 默认保留原条目）".to_string()
            },
            None,
        ));
    }

    bullets
}

struct SummaryBucketStats {
    total: usize,
    pass_cnt: usize,
    field_issue_cnt: usize,
    upgrade_cnt: usize,
    duplicate_cnt: usize,
    not_found_cnt: usize,
    ambiguous_cnt: usize,
    sys_err_cnt: usize,
    rule_cnt: usize,
    llm_cnt: usize,
    human_cnt: usize,
}

fn compute_summary_stats(entries: &[EntryVerificationResult]) -> SummaryBucketStats {
    let mut st = SummaryBucketStats {
        total: entries.len(),
        pass_cnt: 0,
        field_issue_cnt: 0,
        upgrade_cnt: 0,
        duplicate_cnt: 0,
        not_found_cnt: 0,
        ambiguous_cnt: 0,
        sys_err_cnt: 0,
        rule_cnt: 0,
        llm_cnt: 0,
        human_cnt: 0,
    };
    for e in entries {
        match e.adjudicated_by {
            AdjudicatedBy::Rule => st.rule_cnt += 1,
            AdjudicatedBy::Llm => st.llm_cnt += 1,
            AdjudicatedBy::Human => st.human_cnt += 1,
        }
        match e.eval_bucket {
            EvaluationBucket::Pass => st.pass_cnt += 1,
            EvaluationBucket::FieldIssue => st.field_issue_cnt += 1,
            EvaluationBucket::FormalUpgrade => st.upgrade_cnt += 1,
            EvaluationBucket::Duplicate => st.duplicate_cnt += 1,
            EvaluationBucket::NotFound => st.not_found_cnt += 1,
            EvaluationBucket::Ambiguous => st.ambiguous_cnt += 1,
            EvaluationBucket::SystemError => st.sys_err_cnt += 1,
        }
    }
    st
}

/// Clean Swiss 3-Section Print HTML used by Windows WebView2 `PrintToPdf` so Windows & macOS PDFs match 100%.
fn render_swiss_summary_print_html(snap: &RunReportSnapshot) -> Result<String> {
    let en = snap.overview.language.starts_with("en");
    let st = compute_summary_stats(&snap.entries);
    let denom = st.total.max(1) as f64;
    let req_fields_str = snap
        .overview
        .frozen_sources
        .as_ref()
        .and_then(|f| f.required_fields.as_ref())
        .map(|v| v.join(", "))
        .unwrap_or_else(|| "title, author, year, venue".to_string());

    let mut summary_rows = Vec::new();
    let buckets = [
        (if en { "PASS" } else { "通过" }, st.pass_cnt, "#111318"),
        (
            if en { "FIELD ISSUE (Error / Missing)" } else { "关键字段错误或缺失" },
            st.field_issue_cnt,
            "#E11D48",
        ),
        (
            if en { "FORMAL UPGRADE" } else { "可升级正式版" },
            st.upgrade_cnt,
            "#0047AB",
        ),
        (
            if en { "DUPLICATE CITATION" } else { "重复引用" },
            st.duplicate_cnt,
            "#1D4ED8",
        ),
        (
            if en { "UNFOUND / NOT INDEXED" } else { "暂未检出出处" },
            st.not_found_cnt,
            "#52525B",
        ),
    ];
    for (lbl, cnt, color) in buckets {
        let pct = (cnt as f64 * 100.0) / denom;
        let val_s = if en {
            format!("{} ({:.1}%)", cnt, pct)
        } else {
            format!("{} 条 ({:.1}%)", cnt, pct)
        };
        summary_rows.push(format!(
            r#"<div class="bar-row"><div class="bar-lbl">{}</div><div class="bar-track"><div class="bar-fill" style="width:{:.1}%;background:{};"></div></div><div class="bar-val">{}</div></div>"#,
            html_escape(lbl),
            pct.min(100.0),
            color,
            val_s
        ));
    }
    if st.ambiguous_cnt > 0 {
        let pct = (st.ambiguous_cnt as f64 * 100.0) / denom;
        let lbl = if en { "AMBIGUOUS CANDIDATES" } else { "待人工消歧" };
        let val_s = if en {
            format!("{} ({:.1}%)", st.ambiguous_cnt, pct)
        } else {
            format!("{} 条 ({:.1}%)", st.ambiguous_cnt, pct)
        };
        summary_rows.push(format!(
            r#"<div class="bar-row"><div class="bar-lbl">{}</div><div class="bar-track"><div class="bar-fill" style="width:{:.1}%;background:#D97706;"></div></div><div class="bar-val">{}</div></div>"#,
            lbl,
            pct.min(100.0),
            val_s
        ));
    }
    if st.sys_err_cnt > 0 {
        let pct = (st.sys_err_cnt as f64 * 100.0) / denom;
        let lbl = if en { "PARSE / NETWORK ERROR" } else { "解析或网络异常" };
        let val_s = if en {
            format!("{} ({:.1}%)", st.sys_err_cnt, pct)
        } else {
            format!("{} 条 ({:.1}%)", st.sys_err_cnt, pct)
        };
        summary_rows.push(format!(
            r#"<div class="bar-row"><div class="bar-lbl">{}</div><div class="bar-track"><div class="bar-fill" style="width:{:.1}%;background:#991B1B;"></div></div><div class="bar-val">{}</div></div>"#,
            lbl,
            pct.min(100.0),
            val_s
        ));
    }

    let errata_st = compute_errata_process_stats(&snap.entries);
    let errata_banner_html = if en {
        format!(
            r#"<div class="ok-box" style="margin-top:8px;font-family:ui-monospace,Menlo,Consolas,monospace;font-size:10px;"><strong>Stage-3 Human Errata Summary:</strong> Handled {} entries (Accepted Field Fixes: {} &nbsp;·&nbsp; Upgraded to Formal: {} &nbsp;·&nbsp; Merged Duplicates Removed: {} &nbsp;·&nbsp; Disambiguated: {} &nbsp;·&nbsp; Manual BibTeX Edits: {} &nbsp;·&nbsp; Deleted: {} &nbsp;·&nbsp; Kept Original: {}) &nbsp;|&nbsp; Pending Unhandled: {}</div>"#,
            errata_st.handled_total,
            errata_st.field_fixed_cnt,
            errata_st.upgraded_formal_cnt,
            errata_st.merged_deleted_cnt,
            errata_st.disambiguated_cnt,
            errata_st.manual_bibtex_cnt,
            errata_st.deleted_cnt,
            errata_st.kept_original_cnt,
            errata_st.unhandled_issue_cnt
        )
    } else {
        format!(
            r#"<div class="ok-box" style="margin-top:8px;font-family:ui-monospace,Menlo,Consolas,monospace;font-size:10px;"><strong>阶段三人工勘误统计：</strong>已处理 {} 条（接受字段修正 {} 条 · 升级正式版 {} 条 · 合并剔除重复 {} 条 · 消歧采信 {} 条 · 手动替换原文 {} 条 · 确认删除 {} 条 · 确认保留原文 {} 条） &nbsp;|&nbsp; 待处理（默认保留原样）{} 条</div>"#,
            errata_st.handled_total,
            errata_st.field_fixed_cnt,
            errata_st.upgraded_formal_cnt,
            errata_st.merged_deleted_cnt,
            errata_st.disambiguated_cnt,
            errata_st.manual_bibtex_cnt,
            errata_st.deleted_cnt,
            errata_st.kept_original_cnt,
            errata_st.unhandled_issue_cnt
        )
    };
    summary_rows.push(errata_banner_html);

    let tex_impact = compute_tex_citation_impact(&snap.entries);
    if !tex_impact.key_replacements.is_empty()
        || !tex_impact.unmapped_deletions.is_empty()
        || tex_impact.same_key_merges_count > 0
    {
        let mut items_html = String::new();
        for (ord, old_k, new_k) in &tex_impact.key_replacements {
            if en {
                items_html.push_str(&format!(
                    r#"<li><code>#{:02}</code> Replace <code>\cite{{{}}}</code> &rarr; <strong><code>\cite{{{}}}</code></strong> in <code>.tex</code></li>"#,
                    ord,
                    html_escape(old_k),
                    html_escape(new_k)
                ));
            } else {
                items_html.push_str(&format!(
                    r#"<li><code>#{:02}</code> 原引用键 <code>{}</code> 已合并移除 &rarr; 请在 <code>.tex</code> 正文中将 <code>\cite{{{}}}</code> 替换为 <strong><code>\cite{{{}}}</code></strong></li>"#,
                    ord,
                    html_escape(old_k),
                    html_escape(old_k),
                    html_escape(new_k)
                ));
            }
        }
        for (ord, del_k) in &tex_impact.unmapped_deletions {
            if en {
                items_html.push_str(&format!(
                    r#"<li><code>#{:02}</code> Entry <code>{}</code> deleted without replacement &rarr; remove <code>\cite{{{}}}</code> in <code>.tex</code></li>"#,
                    ord,
                    html_escape(del_k),
                    html_escape(del_k)
                ));
            } else {
                items_html.push_str(&format!(
                    r#"<li><code>#{:02}</code> 条目 <code>{}</code> 已从 <code>.bib</code> 删除（无替代项） &rarr; 请检查并移除 <code>.tex</code> 中的 <code>\cite{{{}}}</code></li>"#,
                    ord,
                    html_escape(del_k),
                    html_escape(del_k)
                ));
            }
        }
        if tex_impact.same_key_merges_count > 0 {
            if en {
                items_html.push_str(&format!(
                    r#"<li style="color:#15803D;">{} duplicate merge(s) shared an identical <code>BibKey</code> &mdash; no <code>.tex</code> modification required.</li>"#,
                    tex_impact.same_key_merges_count
                ));
            } else {
                items_html.push_str(&format!(
                    r#"<li style="color:#15803D;">另有 {} 条同名 <code>BibKey</code> 重复项合并：保留键名未变，<code>.tex</code> 正文无需修改。</li>"#,
                    tex_impact.same_key_merges_count
                ));
            }
        }
        let hdr = if en {
            "LaTeX (.tex) Citation Key Update Checklist (Prevent Missing \\cite References):"
        } else {
            "LaTeX (.tex) 正文引用键同步修改清单（避免删除合并条目后编译出现 [?] 引用缺失）："
        };
        summary_rows.push(format!(
            r#"<div class="ok-box" style="margin-top:8px;border-left:3.5px solid #D97706;background:#FFFBEB;font-family:ui-monospace,Menlo,Consolas,monospace;font-size:10px;"><strong>{}</strong><ul style="margin:4px 0 0 18px;padding:0;">{}</ul></div>"#,
            hdr, items_html
        ));
    }

    let issue_entries: Vec<&EntryVerificationResult> = snap
        .entries
        .iter()
        .filter(|e| e.eval_bucket != EvaluationBucket::Pass || e.errata_state.handled)
        .collect();
    let pass_entries: Vec<&EntryVerificationResult> = snap
        .entries
        .iter()
        .filter(|e| {
            e.eval_bucket == EvaluationBucket::Pass
                && !matches!(
                    e.errata_state.mode.as_str(),
                    "DELETE_ENTRY" | "MERGE_DUPLICATE_DELETE"
                )
        })
        .collect();

    let mut issues_html = String::new();
    if issue_entries.is_empty() {
        issues_html.push_str(if en {
            r#"<div class="ok-box">All entries passed verification with no missing required fields, discrepancies, duplicates, or unverified records.</div>"#
        } else {
            r#"<div class="ok-box">全部文献均已核验通过，无字段错误、缺失、重复或未检索到条目。</div>"#
        });
    } else {
        for e in issue_entries {
            let title = entry_display_title(e, en);
            let badge = entry_issue_badge_label(e, en);
            let url_html = match best_entry_clickable_url(e) {
                Some(u) => format!(r#"<div class="link"><a href="{0}">{0}</a></div>"#, html_escape(&u)),
                None => String::new(),
            };
            let mut probs_html = String::new();
            for (line, link_opt) in collect_entry_problem_lines(e, en) {
                if let Some(lu) = link_opt {
                    probs_html.push_str(&format!(
                        r#"<li>{} (<a href="{1}">{1}</a>)</li>"#,
                        html_escape(&line),
                        html_escape(&lu)
                    ));
                } else {
                    probs_html.push_str(&format!(r#"<li>{}</li>"#, html_escape(&line)));
                }
            }
            issues_html.push_str(&format!(
                r#"<div class="issue-item">
                    <div class="row-top"><span class="ord">#{:02}</span> <span class="bkey">{}</span> <span class="badge">{}</span></div>
                    <div class="title">{}</div>
                    {}
                    <ul class="probs">{}</ul>
                   </div>"#,
                e.ordinal,
                html_escape(&e.bibkey),
                html_escape(badge),
                html_escape(&title),
                url_html,
                probs_html
            ));
        }
    }

    let mut pass_html = String::new();
    for e in pass_entries {
        let title = entry_display_title(e, en);
        let url_html = match best_entry_clickable_url(e) {
            Some(u) => format!(r#"<div class="link"><a href="{0}">{0}</a></div>"#, html_escape(&u)),
            None => if en {
                r#"<div class="muted">Verified offline (no public external URL)</div>"#.to_string()
            } else {
                r#"<div class="muted">无公开外部链接</div>"#.to_string()
            },
        };
        pass_html.push_str(&format!(
            r#"<div class="pass-item">
                <div><span class="ord">#{:02}</span> <span class="bkey">{}</span> — <span class="ptitle">{}</span></div>
                {}
               </div>"#,
            e.ordinal,
            html_escape(&e.bibkey),
            html_escape(&title),
            url_html
        ));
    }

    let exp_short = html_escape(&snap.exported_at.chars().take(16).collect::<String>());
    let fname_esc = html_escape(&snap.overview.file_name);
    let reqs_esc = html_escape(&req_fields_str);
    let html_lang = if en { "en" } else { "zh-CN" };
    let h1_title = if en {
        "BIBTRACE · REFERENCE VERIFICATION & PROVENANCE REPORT"
    } else {
        "BIBTRACE 引溯 · 参考文献核验汇总报告"
    };
    let meta_html = if en {
        format!(
            "File: {} &nbsp;|&nbsp; Total: {} entries &nbsp;|&nbsp; Required Fields: {} &nbsp;|&nbsp; Adjudication: R1 Rules {} / R2 LLM {} / R3 Human {} &nbsp;|&nbsp; Exported: {}",
            fname_esc, st.total, reqs_esc, st.rule_cnt, st.llm_cnt, st.human_cnt, exp_short
        )
    } else {
        format!(
            "文件: {} &nbsp;|&nbsp; 总条目: {} 条 &nbsp;|&nbsp; 必填字段: {} &nbsp;|&nbsp; 定案: 第1轮规则 {} / 第2轮LLM {} / 人工 {} &nbsp;|&nbsp; 时间: {}",
            fname_esc, st.total, reqs_esc, st.rule_cnt, st.llm_cnt, st.human_cnt, exp_short
        )
    };
    let h2_s1 = if en {
        "01 / EXECUTIVE SUMMARY".to_string()
    } else {
        "01 / 核验汇总总览".to_string()
    };
    let h2_s2 = if en {
        format!("02 / ACTIONABLE ISSUES & UPGRADES ({} entries)", snap.entries.len() - st.pass_cnt)
    } else {
        format!("02 / 需关注与异常文献 ({} 条)", snap.entries.len() - st.pass_cnt)
    };
    let h2_s3 = if en {
        format!("03 / VERIFIED REFERENCES & LINKS ({} entries)", st.pass_cnt)
    } else {
        format!("03 / 核验通过文献清册 ({} 条)", st.pass_cnt)
    };

    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="{html_lang}">
<head>
<meta charset="UTF-8">
<title>BibTrace Report — {fname}</title>
<style>
  body {{ font-family: -apple-system, "PingFang SC", "Microsoft YaHei", "Helvetica Neue", Arial, sans-serif; color: #111318; margin: 24px 32px; font-size: 11px; line-height: 1.45; }}
  h1 {{ font-size: 18px; margin: 0 0 4px 0; letter-spacing: -0.01em; }}
  .meta {{ font-family: ui-monospace, Menlo, Consolas, monospace; font-size: 10px; color: #52525B; padding-bottom: 10px; border-bottom: 2px solid #111318; margin-bottom: 14px; }}
  h2 {{ font-family: ui-monospace, Menlo, Consolas, monospace; font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; border-bottom: 1px solid #111318; padding-bottom: 4px; margin: 16px 0 8px 0; }}
  .bar-row {{ display: flex; align-items: center; gap: 10px; margin: 5px 0; font-family: ui-monospace, Menlo, Consolas, monospace; font-size: 10px; }}
  .bar-lbl {{ width: 220px; }}
  .bar-track {{ flex: 1; height: 8px; background: #ECECEF; }}
  .bar-fill {{ height: 100%; }}
  .bar-val {{ width: 95px; text-align: right; font-weight: 700; }}
  .issue-item {{ border-left: 2.5px solid #E11D48; padding: 5px 0 5px 10px; margin: 8px 0; page-break-inside: avoid; }}
  .row-top {{ font-family: ui-monospace, Menlo, Consolas, monospace; font-size: 10.5px; }}
  .ord {{ color: #52525B; font-family: ui-monospace, Menlo, Consolas, monospace; }}
  .bkey {{ font-weight: 700; font-family: ui-monospace, Menlo, Consolas, monospace; }}
  .badge {{ background: #E11D48; color: #FFF; padding: 1px 6px; font-size: 9.5px; margin-left: 6px; }}
  .title {{ font-weight: 600; margin-top: 2px; }}
  .link a {{ color: #0047AB; text-decoration: underline; font-family: ui-monospace, Menlo, Consolas, monospace; font-size: 9.8px; word-break: break-all; }}
  .probs {{ margin: 3px 0 0 16px; padding: 0; color: #BE123C; font-size: 10px; }}
  .pass-item {{ padding: 4px 0; border-bottom: 1px solid #E4E4E7; page-break-inside: avoid; }}
  .ptitle {{ font-weight: 500; }}
  .ok-box {{ padding: 8px 10px; border: 1px solid #111318; background: #FAFAFA; font-size: 10.5px; }}
  .muted {{ color: #71717A; font-size: 9.5px; }}
</style>
</head>
<body>
  <h1>{h1_title}</h1>
  <div class="meta">{meta_html}</div>
  <h2>{h2_s1}</h2>
  {bars}
  <h2>{h2_s2}</h2>
  {issues}
  <h2>{h2_s3}</h2>
  {passes}
</body>
</html>"#,
        html_lang = html_lang,
        fname = fname_esc,
        h1_title = h1_title,
        meta_html = meta_html,
        h2_s1 = html_escape(&h2_s1),
        h2_s2 = html_escape(&h2_s2),
        h2_s3 = html_escape(&h2_s3),
        bars = summary_rows.join("\n"),
        issues = issues_html,
        passes = pass_html,
    ))
}

/// Generates a clean, proportional Swiss-typographic 3-Section A4 Portrait vector PDF (`595.28 x 841.89 pt`):
/// - Dual-font proportional layout: Standard Type1 `Helvetica` / `Helvetica-Bold` (`WinAnsiEncoding`) for crisp
///   proportional English titles, European accented names, BibKeys, and clickable URLs + `STSong-Light` (`UniGB-UTF16-H`)
///   exclusively for CJK ideographs (eliminating fullwidth ASCII stretching and missing-glyph tofu!).
/// - 3 concise sections:
///   `01 / 核验汇总总览` -> `02 / 需关注与异常文献（链接 + 具体问题）` -> `03 / 核验通过文献清册（仅标题 + 可点击链接）`.
pub fn render_vector_pdf_bytes(snap: &RunReportSnapshot) -> Result<Vec<u8>> {
    const PAGE_W: f64 = 595.28;
    const PAGE_H: f64 = 841.89;
    const MARGIN_X: f64 = 38.0;
    const CONTENT_W: f64 = PAGE_W - 2.0 * MARGIN_X;
    const TOP_Y: f64 = 796.0;
    const BOTTOM_Y: f64 = 46.0;

    #[derive(Clone)]
    enum PdfDrawOp {
        Text {
            x: f64,
            y: f64,
            size: f64,
            bold: bool,
            text: String,
            color_rgb: (f64, f64, f64),
        },
        Rect {
            x: f64,
            y: f64,
            w: f64,
            h: f64,
            fill_rgb: (f64, f64, f64),
        },
        Line {
            x1: f64,
            y1: f64,
            x2: f64,
            y2: f64,
            width: f64,
            stroke_rgb: (f64, f64, f64),
        },
    }

    #[derive(Clone)]
    struct LinkAnnotSpec {
        rect: [f64; 4],
        uri: String,
    }

    struct PageCanvas {
        ops: Vec<PdfDrawOp>,
        links: Vec<LinkAnnotSpec>,
    }

    let mut pages: Vec<PageCanvas> = vec![PageCanvas {
        ops: Vec::new(),
        links: Vec::new(),
    }];
    let mut cur_y = TOP_Y;
    let en = snap.overview.language.starts_with("en");

    let ensure_space = |pages: &mut Vec<PageCanvas>, cur_y: &mut f64, needed: f64| {
        if *cur_y - needed < BOTTOM_Y {
            pages.push(PageCanvas {
                ops: Vec::new(),
                links: Vec::new(),
            });
            *cur_y = TOP_Y;
        }
    };

    let emit_wrapped = |pages: &mut Vec<PageCanvas>,
                        cur_y: &mut f64,
                        text: &str,
                        size: f64,
                        bold: bool,
                        line_h: f64,
                        indent: f64,
                        color: (f64, f64, f64),
                        link_url: Option<&str>| {
        let max_w = (CONTENT_W - indent).max(80.0);
        let lines = wrap_proportional_lines(text, size, bold, max_w);
        for ln in lines {
            ensure_space(pages, cur_y, line_h + 2.0);
            let x = MARGIN_X + indent;
            let y = *cur_y;
            let line_w = measure_mixed_text_pt(&ln, size, bold).min(max_w);
            let pg = pages.last_mut().unwrap();
            pg.ops.push(PdfDrawOp::Text {
                x,
                y,
                size,
                bold,
                text: ln,
                color_rgb: color,
            });
            if let Some(u) = link_url {
                pg.links.push(LinkAnnotSpec {
                    rect: [x, y - 2.0, x + line_w.max(36.0), y + size],
                    uri: u.to_string(),
                });
            }
            *cur_y -= line_h;
        }
    };

    // Optional partial-run notice banner
    if snap.is_partial {
        pages[0].ops.push(PdfDrawOp::Rect {
            x: MARGIN_X,
            y: cur_y - 13.0,
            w: CONTENT_W,
            h: 17.0,
            fill_rgb: (0.99, 0.92, 0.93),
        });
        pages[0].ops.push(PdfDrawOp::Text {
            x: MARGIN_X + 6.0,
            y: cur_y - 8.5,
            size: 8.8,
            bold: true,
            text: if en {
                "PARTIAL EXPORT: Verification run was not yet completed at export time".to_string()
            } else {
                "部分结果：导出时核验任务尚未全部完成".to_string()
            },
            color_rgb: (0.82, 0.08, 0.25),
        });
        cur_y -= 22.0;
    }

    // Header
    emit_wrapped(
        &mut pages,
        &mut cur_y,
        if en {
            "BIBTRACE · REFERENCE VERIFICATION & PROVENANCE REPORT"
        } else {
            "BIBTRACE 引溯 · 参考文献核验汇总报告"
        },
        15.0,
        true,
        20.0,
        0.0,
        (0.07, 0.08, 0.09),
        None,
    );

    let st = compute_summary_stats(&snap.entries);
    let req_fields_str = snap
        .overview
        .frozen_sources
        .as_ref()
        .and_then(|f| f.required_fields.as_ref())
        .map(|v| v.join(", "))
        .unwrap_or_else(|| "title, author, year, venue".to_string());
    let exp_short: String = snap.exported_at.chars().take(16).collect();

    emit_wrapped(
        &mut pages,
        &mut cur_y,
        &if en {
            format!(
                "File: {}   |   Total: {} entries   |   Required Fields: {}   |   Exported: {}",
                snap.overview.file_name, st.total, req_fields_str, exp_short
            )
        } else {
            format!(
                "文件: {}   |   总条目: {} 条   |   必填要求: {}   |   导出: {}",
                snap.overview.file_name, st.total, req_fields_str, exp_short
            )
        },
        8.4,
        false,
        12.5,
        0.0,
        (0.32, 0.32, 0.36),
        None,
    );
    emit_wrapped(
        &mut pages,
        &mut cur_y,
        &if en {
            format!(
                "Adjudication Breakdown: Round 1 (Rules): {}   |   Round 2 (LLM / Web Search): {}   |   Round 3 (Human): {}",
                st.rule_cnt, st.llm_cnt, st.human_cnt
            )
        } else {
            format!(
                "核验轮次分布: 第 1 轮规则自动定案 {} 条   |   第 2 轮 LLM 终审/联网核验 {} 条   |   第 3 轮人工确认 {} 条",
                st.rule_cnt, st.llm_cnt, st.human_cnt
            )
        },
        8.2,
        false,
        12.0,
        0.0,
        (0.32, 0.32, 0.36),
        None,
    );

    pages.last_mut().unwrap().ops.push(PdfDrawOp::Line {
        x1: MARGIN_X,
        y1: cur_y + 3.0,
        x2: PAGE_W - MARGIN_X,
        y2: cur_y + 3.0,
        width: 1.4,
        stroke_rgb: (0.07, 0.08, 0.09),
    });
    cur_y -= 12.0;

    // =========================================================================
    // SECTION 01: EXECUTIVE SUMMARY
    // =========================================================================
    emit_wrapped(
        &mut pages,
        &mut cur_y,
        if en {
            "01 / EXECUTIVE SUMMARY"
        } else {
            "01 / 核验汇总总览"
        },
        10.2,
        true,
        15.0,
        0.0,
        (0.07, 0.08, 0.09),
        None,
    );

    let denom = st.total.max(1) as f64;
    let mut summary_bars: Vec<(&str, usize, (f64, f64, f64), bool)> = vec![
        (
            if en { "PASS" } else { "通过" },
            st.pass_cnt,
            (0.07, 0.08, 0.09),
            false,
        ),
        (
            if en {
                "FIELD ISSUE (Error / Missing)"
            } else {
                "关键字段错误/缺失"
            },
            st.field_issue_cnt,
            (0.88, 0.11, 0.28),
            true,
        ),
        (
            if en { "FORMAL UPGRADE" } else { "可升级正式版" },
            st.upgrade_cnt,
            (0.00, 0.28, 0.67),
            false,
        ),
        (
            if en { "DUPLICATE CITATION" } else { "重复引用" },
            st.duplicate_cnt,
            (0.15, 0.38, 0.85),
            false,
        ),
        (
            if en {
                "UNFOUND / NOT INDEXED"
            } else {
                "暂未检出出处"
            },
            st.not_found_cnt,
            (0.38, 0.38, 0.42),
            false,
        ),
    ];
    if st.ambiguous_cnt > 0 {
        summary_bars.push((
            if en { "AMBIGUOUS CANDIDATES" } else { "待人工消歧" },
            st.ambiguous_cnt,
            (0.82, 0.45, 0.04),
            false,
        ));
    }
    if st.sys_err_cnt > 0 {
        summary_bars.push((
            if en { "PARSE / NETWORK ERROR" } else { "解析或网络异常" },
            st.sys_err_cnt,
            (0.60, 0.11, 0.11),
            false,
        ));
    }

    for (label, cnt, rgb, is_field_err_row) in summary_bars {
        ensure_space(&mut pages, &mut cur_y, 13.5);
        let pct = if st.total == 0 {
            0.0
        } else {
            (cnt as f64 * 100.0) / denom
        };
        let pg = pages.last_mut().unwrap();
        pg.ops.push(PdfDrawOp::Text {
            x: MARGIN_X,
            y: cur_y,
            size: 8.4,
            bold: false,
            text: label.to_string(),
            color_rgb: (0.12, 0.12, 0.15),
        });
        let bar_x = MARGIN_X + 175.0;
        let bar_max_w = 245.0;
        pg.ops.push(PdfDrawOp::Rect {
            x: bar_x,
            y: cur_y - 0.8,
            w: bar_max_w,
            h: 7.5,
            fill_rgb: (0.93, 0.93, 0.95),
        });
        let fill_w = (bar_max_w * (pct / 100.0)).min(bar_max_w);
        if fill_w > 0.5 {
            pg.ops.push(PdfDrawOp::Rect {
                x: bar_x,
                y: cur_y - 0.8,
                w: fill_w,
                h: 7.5,
                fill_rgb: rgb,
            });
        }
        pg.ops.push(PdfDrawOp::Text {
            x: bar_x + bar_max_w + 10.0,
            y: cur_y,
            size: 8.4,
            bold: cnt > 0,
            text: if en {
                format!("{} ({:.1}%)", cnt, pct)
            } else {
                format!("{} 条 ({:.1}%)", cnt, pct)
            },
            color_rgb: if cnt > 0 && is_field_err_row {
                (0.85, 0.09, 0.26)
            } else {
                (0.10, 0.10, 0.12)
            },
        });
        cur_y -= 12.5;
    }

    let errata_st = compute_errata_process_stats(&snap.entries);
    let errata_line = if en {
        format!(
            "Stage-3 Human Errata: Handled {}  (Field Fixes: {} | Upgraded Formal: {} | Merged Dups Removed: {} | Disambiguated: {} | Manual BibTeX: {} | Deleted: {} | Kept Original: {})  |  Unhandled: {}",
            errata_st.handled_total,
            errata_st.field_fixed_cnt,
            errata_st.upgraded_formal_cnt,
            errata_st.merged_deleted_cnt,
            errata_st.disambiguated_cnt,
            errata_st.manual_bibtex_cnt,
            errata_st.deleted_cnt,
            errata_st.kept_original_cnt,
            errata_st.unhandled_issue_cnt
        )
    } else {
        format!(
            "阶段三人工勘误统计: 已处理 {} 条（接受字段修正 {} · 升级正式版 {} · 合并剔除重复 {} · 消歧采信 {} · 手动替换原文 {} · 确认删除 {} · 保留原文 {}） | 未操作 {} 条",
            errata_st.handled_total,
            errata_st.field_fixed_cnt,
            errata_st.upgraded_formal_cnt,
            errata_st.merged_deleted_cnt,
            errata_st.disambiguated_cnt,
            errata_st.manual_bibtex_cnt,
            errata_st.deleted_cnt,
            errata_st.kept_original_cnt,
            errata_st.unhandled_issue_cnt
        )
    };
    cur_y -= 3.0;
    emit_wrapped(
        &mut pages,
        &mut cur_y,
        &errata_line,
        8.2,
        true,
        11.8,
        0.0,
        (0.00, 0.28, 0.67),
        None,
    );

    let tex_impact = compute_tex_citation_impact(&snap.entries);
    if !tex_impact.key_replacements.is_empty()
        || !tex_impact.unmapped_deletions.is_empty()
        || tex_impact.same_key_merges_count > 0
    {
        cur_y -= 4.0;
        emit_wrapped(
            &mut pages,
            &mut cur_y,
            if en {
                "LaTeX (.tex) Citation Key Update Checklist (prevent undefined \\cite after .bib merge/deletion):"
            } else {
                "LaTeX (.tex) 正文引用键同步修改清单（合并/删除异名条目后请同步替换 .tex 中的 \\cite）："
            },
            8.4,
            true,
            12.0,
            0.0,
            (0.76, 0.35, 0.02),
            None,
        );
        for (ord, old_k, new_k) in &tex_impact.key_replacements {
            let line = if en {
                format!(
                    "• #{:02}  Replace \\cite{{{}}}  ->  \\cite{{{}}}  in .tex",
                    ord, old_k, new_k
                )
            } else {
                format!(
                    "• #{:02}  原键 {} 已合并移除  ->  请在 .tex 中将 \\cite{{{}}} 替换为 \\cite{{{}}}",
                    ord, old_k, old_k, new_k
                )
            };
            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &line,
                8.1,
                false,
                11.2,
                8.0,
                (0.76, 0.35, 0.02),
                None,
            );
        }
        for (ord, del_k) in &tex_impact.unmapped_deletions {
            let line = if en {
                format!(
                    "• #{:02}  Entry `{}` deleted without replacement  ->  remove \\cite{{{}}} in .tex",
                    ord, del_k, del_k
                )
            } else {
                format!(
                    "• #{:02}  条目 `{}` 已从 .bib 删除（无替代项）  ->  请检查并移除 .tex 中的 \\cite{{{}}}",
                    ord, del_k, del_k
                )
            };
            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &line,
                8.1,
                false,
                11.2,
                8.0,
                (0.82, 0.08, 0.25),
                None,
            );
        }
        if tex_impact.same_key_merges_count > 0 {
            let same_line = if en {
                format!(
                    "• {} duplicate merge(s) had identical BibKeys — no .tex changes needed.",
                    tex_impact.same_key_merges_count
                )
            } else {
                format!(
                    "• 另有 {} 条同名 BibKey 重复项合并：保留键名相同，.tex 正文无需修改。",
                    tex_impact.same_key_merges_count
                )
            };
            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &same_line,
                8.0,
                false,
                11.0,
                8.0,
                (0.10, 0.45, 0.22),
                None,
            );
        }
    }

    cur_y -= 6.0;
    pages.last_mut().unwrap().ops.push(PdfDrawOp::Line {
        x1: MARGIN_X,
        y1: cur_y + 4.0,
        x2: PAGE_W - MARGIN_X,
        y2: cur_y + 4.0,
        width: 0.7,
        stroke_rgb: (0.75, 0.75, 0.78),
    });
    cur_y -= 8.0;

    // =========================================================================
    // SECTION 02: ACTIONABLE ISSUES & HUMAN ERRATA LOG
    // =========================================================================
    let issue_entries: Vec<&EntryVerificationResult> = snap
        .entries
        .iter()
        .filter(|e| e.eval_bucket != EvaluationBucket::Pass || e.errata_state.handled)
        .collect();
    let pass_entries: Vec<&EntryVerificationResult> = snap
        .entries
        .iter()
        .filter(|e| {
            e.eval_bucket == EvaluationBucket::Pass
                && !matches!(
                    e.errata_state.mode.as_str(),
                    "DELETE_ENTRY" | "MERGE_DUPLICATE_DELETE"
                )
        })
        .collect();

    emit_wrapped(
        &mut pages,
        &mut cur_y,
        &if en {
            format!("02 / ACTIONABLE ISSUES & UPGRADES ({} entries)", issue_entries.len())
        } else {
            format!("02 / 需关注与异常文献 ({} 条)", issue_entries.len())
        },
        10.2,
        true,
        15.0,
        0.0,
        (0.07, 0.08, 0.09),
        None,
    );

    if issue_entries.is_empty() {
        emit_wrapped(
            &mut pages,
            &mut cur_y,
            if en {
                "All entries passed verification with no missing required fields, discrepancies, duplicates, or unverified records."
            } else {
                "全部文献均已核验通过，无关键字段错误、缺失、重复引用或未检索到条目。"
            },
            8.8,
            false,
            14.0,
            4.0,
            (0.15, 0.45, 0.25),
            None,
        );
    } else {
        for e in &issue_entries {
            let probs = collect_entry_problem_lines(e, en);
            let url_opt = best_entry_clickable_url(e);
            let est_h = 26.0 + (probs.len() as f64) * 12.0 + if url_opt.is_some() { 12.0 } else { 0.0 };
            ensure_space(&mut pages, &mut cur_y, est_h.min(95.0));

            let badge = entry_issue_badge_label(e, en);
            let is_blue_bucket = matches!(
                e.eval_bucket,
                EvaluationBucket::FormalUpgrade | EvaluationBucket::Duplicate
            );
            let accent_rgb = if is_blue_bucket {
                (0.00, 0.28, 0.67)
            } else {
                (0.86, 0.09, 0.26)
            };

            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &format!("#{:02}  {}   [{}]", e.ordinal, e.bibkey, badge),
                9.2,
                true,
                12.5,
                0.0,
                accent_rgb,
                None,
            );

            let mut title_line = entry_display_title(e, en);
            if e.eval_bucket == EvaluationBucket::NotFound {
                if let Some(au) = e.normalized_fields.get("author") {
                    let y_s = e.normalized_fields.get("year").map(|s| s.as_str()).unwrap_or("");
                    title_line = format!("{}  ({} {})", title_line, au, y_s);
                }
            }
            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &title_line,
                8.8,
                false,
                11.8,
                10.0,
                (0.08, 0.08, 0.10),
                None,
            );

            if let Some(u) = &url_opt {
                emit_wrapped(
                    &mut pages,
                    &mut cur_y,
                    u,
                    8.1,
                    false,
                    11.2,
                    10.0,
                    (0.00, 0.28, 0.67),
                    Some(u.as_str()),
                );
            }

            for (pline, plink) in probs {
                emit_wrapped(
                    &mut pages,
                    &mut cur_y,
                    &format!("• {}", pline),
                    8.2,
                    false,
                    11.2,
                    14.0,
                    accent_rgb,
                    plink.as_deref(),
                );
            }
            cur_y -= 4.5;
        }
    }

    cur_y -= 6.0;
    ensure_space(&mut pages, &mut cur_y, 32.0);
    pages.last_mut().unwrap().ops.push(PdfDrawOp::Line {
        x1: MARGIN_X,
        y1: cur_y + 4.0,
        x2: PAGE_W - MARGIN_X,
        y2: cur_y + 4.0,
        width: 0.7,
        stroke_rgb: (0.75, 0.75, 0.78),
    });
    cur_y -= 8.0;

    // =========================================================================
    // SECTION 03: VERIFIED PASSING REFERENCES (Clean Title + Clickable Link Only)
    // =========================================================================
    emit_wrapped(
        &mut pages,
        &mut cur_y,
        &if en {
            format!("03 / VERIFIED REFERENCES & LINKS ({} entries)", pass_entries.len())
        } else {
            format!("03 / 核验通过文献清册 ({} 条)", pass_entries.len())
        },
        10.2,
        true,
        15.0,
        0.0,
        (0.07, 0.08, 0.09),
        None,
    );

    if pass_entries.is_empty() {
        emit_wrapped(
            &mut pages,
            &mut cur_y,
            if en {
                "No verified passing entries yet."
            } else {
                "暂无已核验通过条目。"
            },
            8.5,
            false,
            12.0,
            4.0,
            (0.42, 0.42, 0.46),
            None,
        );
    } else {
        for e in &pass_entries {
            ensure_space(&mut pages, &mut cur_y, 26.0);
            let title = entry_display_title(e, en);
            emit_wrapped(
                &mut pages,
                &mut cur_y,
                &format!("#{:02}  {}  —  {}", e.ordinal, e.bibkey, title),
                8.7,
                false,
                11.5,
                0.0,
                (0.08, 0.08, 0.10),
                None,
            );

            if let Some(u) = best_entry_clickable_url(e) {
                emit_wrapped(
                    &mut pages,
                    &mut cur_y,
                    &u,
                    8.0,
                    false,
                    11.0,
                    18.0,
                    (0.00, 0.28, 0.67),
                    Some(u.as_str()),
                );
            }
            cur_y -= 3.2;
        }
    }

    // =========================================================================
    // Assemble PDF Document:
    //   /F1 = Helvetica (WinAnsiEncoding, proportional Latin + Western European accents + bullets/dashes)
    //   /F2 = Helvetica-Bold (WinAnsiEncoding)
    //   /F3 = STSong-Light (UniGB-UTF16-H, used ONLY for pure CJK characters!)
    // =========================================================================
    let mut doc = Document::with_version("1.5");
    let pages_root_id = doc.new_object_id();

    let font_helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let font_helv_bold_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    // Collect all CJK characters used across pages so we embed a tiny subsetted TrueType `/FontFile2`
    // containing ONLY the exact CJK glyph outlines needed (and skip CJK font embedding when 100% pure English!).
    let cjk_face_opt = SYSTEM_CJK_TTF.as_ref();
    let mut used_gid_to_char: BTreeMap<u16, char> = BTreeMap::new();
    if let Some(face) = cjk_face_opt {
        if !en {
            for ch in "引溯第页".chars() {
                let gid = face.lookup_gid(ch);
                if gid != 0 {
                    used_gid_to_char.insert(gid, ch);
                }
            }
        }
        for pg in &pages {
            for op in &pg.ops {
                if let PdfDrawOp::Text { text, .. } = op {
                    for ch in text.chars() {
                        if is_cjk_glyph(ch) {
                            let gid = face.lookup_gid(ch);
                            if gid != 0 {
                                used_gid_to_char.insert(gid, ch);
                            }
                        }
                    }
                }
            }
        }
    }

    let font_cjk_id = if let (Some(face), false) = (cjk_face_opt, used_gid_to_char.is_empty()) {
        let used_gids: BTreeSet<u16> = used_gid_to_char.keys().copied().collect();
        let subset_ttf = face.build_subset_ttf(&used_gids);
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::fast());
        let _ = zenc.write_all(&subset_ttf);
        let compressed_ttf = zenc.finish().unwrap_or_default();

        let ff2_id = doc.add_object(Stream::new(
            dictionary! {
                "Filter" => "FlateDecode",
                "Length1" => subset_ttf.len() as i64,
            },
            compressed_ttf,
        ));
        let fdesc_id = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "BibTraceCJKSubset",
            "Flags" => 4,
            "FontBBox" => vec![(-200).into(), (-300).into(), 1200.into(), 1000.into()],
            "ItalicAngle" => 0,
            "Ascent" => 880,
            "Descent" => -120,
            "CapHeight" => 750,
            "StemV" => 80,
            "FontFile2" => ff2_id,
        });
        let cid_font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "BibTraceCJKSubset",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "FontDescriptor" => fdesc_id,
            "DW" => 1000,
            "CIDToGIDMap" => "Identity",
        });

        let to_uni_bytes = build_gid_to_unicode_cmap(&used_gid_to_char);
        let to_uni_id = doc.add_object(Stream::new(dictionary! {}, to_uni_bytes));

        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "BibTraceCJKSubset",
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![cid_font_id.into()],
            "ToUnicode" => to_uni_id,
        })
    } else {
        let cid_font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType0",
            "BaseFont" => "STSong-Light",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("GB1"),
                "Supplement" => 4,
            },
            "DW" => 1000,
        });
        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "STSong-Light",
            "Encoding" => "UniGB-UTF16-H",
            "DescendantFonts" => vec![cid_font_id.into()],
        })
    };

    let total_pages = pages.len();
    let mut page_ids: Vec<Object> = Vec::with_capacity(total_pages);

    for (p_idx, mut pg) in pages.into_iter().enumerate() {
        pg.ops.push(PdfDrawOp::Line {
            x1: MARGIN_X,
            y1: 31.0,
            x2: PAGE_W - MARGIN_X,
            y2: 31.0,
            width: 0.4,
            stroke_rgb: (0.80, 0.80, 0.84),
        });
        pg.ops.push(PdfDrawOp::Text {
            x: MARGIN_X,
            y: 20.0,
            size: 7.8,
            bold: false,
            text: if en {
                format!(
                    "BibTrace · {}          Page {} / {}",
                    snap.overview.file_name,
                    p_idx + 1,
                    total_pages
                )
            } else {
                format!(
                    "BibTrace 引溯 · {}          第 {} / {} 页",
                    snap.overview.file_name,
                    p_idx + 1,
                    total_pages
                )
            },
            color_rgb: (0.42, 0.42, 0.46),
        });

        let mut stream_buf = String::with_capacity(8192);
        for op in &pg.ops {
            match op {
                PdfDrawOp::Text {
                    x,
                    y,
                    size,
                    bold,
                    text,
                    color_rgb,
                } => {
                    emit_dual_font_pdf_text(
                        &mut stream_buf,
                        *x,
                        *y,
                        *size,
                        *bold,
                        text,
                        *color_rgb,
                        cjk_face_opt,
                    );
                }
                PdfDrawOp::Rect {
                    x,
                    y,
                    w,
                    h,
                    fill_rgb,
                } => {
                    stream_buf.push_str(&format!(
                        "q {:.3} {:.3} {:.3} rg {:.2} {:.2} {:.2} {:.2} re f Q\n",
                        fill_rgb.0, fill_rgb.1, fill_rgb.2, x, y, w, h
                    ));
                }
                PdfDrawOp::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    stroke_rgb,
                } => {
                    stream_buf.push_str(&format!(
                        "q {:.3} {:.3} {:.3} RG {:.2} w {:.2} {:.2} m {:.2} {:.2} l S Q\n",
                        stroke_rgb.0, stroke_rgb.1, stroke_rgb.2, width, x1, y1, x2, y2
                    ));
                }
            }
        }

        let content_id = doc.add_object(Stream::new(dictionary! {}, stream_buf.into_bytes()));

        let mut annot_objs: Vec<Object> = Vec::new();
        for lk in &pg.links {
            let annot_id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Link",
                "Rect" => vec![
                    lk.rect[0].into(),
                    lk.rect[1].into(),
                    lk.rect[2].into(),
                    lk.rect[3].into(),
                ],
                "Border" => vec![0.into(), 0.into(), 0.into()],
                "A" => dictionary! {
                    "Type" => "Action",
                    "S" => "URI",
                    "URI" => Object::string_literal(lk.uri.as_str()),
                },
            });
            annot_objs.push(annot_id.into());
        }

        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_root_id,
            "MediaBox" => vec![0.into(), 0.into(), PAGE_W.into(), PAGE_H.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {
                "Font" => dictionary! {
                    "F1" => font_helv_id,
                    "F2" => font_helv_bold_id,
                    "F3" => font_cjk_id,
                },
            },
        };
        if !annot_objs.is_empty() {
            page_dict.set("Annots", annot_objs);
        }

        let page_id = doc.add_object(page_dict);
        page_ids.push(page_id.into());
    }

    doc.objects.insert(
        pages_root_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids,
            "Count" => total_pages as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_root_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();

    let mut out_bytes = Vec::new();
    doc.save_to(&mut out_bytes)?;
    Ok(out_bytes)
}

fn is_cjk_glyph(c: char) -> bool {
    let u = c as u32;
    (0x2E80..=0x9FFF).contains(&u)
        || (0x3000..=0x303F).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFF01..=0xFF60).contains(&u)
}

/// Maps a non-CJK character to one or more `WinAnsiEncoding` bytes (`Helvetica` / `Helvetica-Bold`).
/// Covers ASCII, Western European accented letters (`Á..ÿ`), bullets (`•`), dashes (`–`, `—`), quotes,
/// and gracefully folds non-WinAnsi Eastern European letters (`ł->l`, `ń->n`, `č->c`) and arrows (`→` -> `->`)
/// so zero missing-glyph boxes ever appear!
fn push_winansi_bytes(c: char, out: &mut Vec<u8>) {
    let code = c as u32;
    if (0x20..=0x7E).contains(&code) || (0xA1..=0xFF).contains(&code) {
        out.push(code as u8);
        return;
    }
    match c {
        '\u{00A0}' => out.push(0x20),
        '•' | '·' => out.push(0x95),
        '–' | '−' => out.push(0x96),
        '—' => out.push(0x97),
        '‘' => out.push(0x91),
        '’' => out.push(0x92),
        '“' => out.push(0x93),
        '”' => out.push(0x94),
        '…' => out.push(0x85),
        'Œ' => out.push(0x8C),
        'œ' => out.push(0x9C),
        'Š' => out.push(0x8A),
        'š' => out.push(0x9A),
        'Ÿ' => out.push(0x9F),
        'Ž' => out.push(0x8E),
        'ž' => out.push(0x9E),
        '€' => out.push(0x80),
        '→' | '↗' => out.extend_from_slice(b"->"),
        '⚠' => out.push(b'!'),
        _ => {
            let folded = fold_latin_diacritics(&c.to_string());
            let mut any = false;
            for fc in folded.chars() {
                let fcode = fc as u32;
                if (0x20..=0x7E).contains(&fcode) || (0xA1..=0xFF).contains(&fcode) {
                    out.push(fcode as u8);
                    any = true;
                }
            }
            if !any {
                out.push(b' ');
            }
        }
    }
}

fn winansi_byte_em_width(b: u8, bold: bool) -> f64 {
    let base: f64 = match b {
        b' ' => 0.278,
        b'!' | b'|' | b':' | b';' | b'.' | b',' | b'\'' => 0.278,
        b'i' | b'l' | b'j' => 0.235,
        b'I' | b't' | b'f' | b'r' | b'(' | b')' | b'[' | b']' | b'/' => 0.315,
        b'm' | b'w' => 0.833,
        b'M' | b'W' => 0.889,
        b'A'..=b'Z' => 0.685,
        b'0'..=b'9' => 0.556,
        0x96 => 0.556, // en-dash
        0x97 => 1.000, // em-dash
        0x95 => 0.350, // bullet
        _ => 0.535,
    };
    if bold {
        (base * 1.05).min(1.0)
    } else {
        base
    }
}

fn char_width_pt(c: char, size: f64, bold: bool) -> f64 {
    if is_cjk_glyph(c) {
        size * 1.0
    } else {
        let mut buf = Vec::with_capacity(2);
        push_winansi_bytes(c, &mut buf);
        buf.into_iter()
            .map(|b| winansi_byte_em_width(b, bold) * size)
            .sum()
    }
}

fn measure_mixed_text_pt(s: &str, size: f64, bold: bool) -> f64 {
    s.chars().map(|c| char_width_pt(c, size, bold)).sum()
}

fn wrap_proportional_lines(text: &str, size: f64, bold: bool, max_w: f64) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for raw_para in text.split('\n') {
        let mut cur = String::new();
        let mut cur_w = 0.0;
        let mut last_break_byte: Option<(usize, f64)> = None;

        for ch in raw_para.chars() {
            let cw = char_width_pt(ch, size, bold);
            if cur_w + cw > max_w && !cur.is_empty() {
                if let Some((brk_idx, brk_w)) = last_break_byte {
                    if brk_idx > 0 && brk_idx < cur.len() && cur_w - brk_w < max_w * 0.45 {
                        let head = cur[..brk_idx].trim_end().to_string();
                        let tail = cur[brk_idx..].trim_start().to_string();
                        lines.push(head);
                        cur_w = measure_mixed_text_pt(&tail, size, bold);
                        cur = tail;
                        last_break_byte = None;
                    } else {
                        lines.push(cur.clone());
                        cur.clear();
                        cur_w = 0.0;
                        last_break_byte = None;
                    }
                } else {
                    lines.push(cur.clone());
                    cur.clear();
                    cur_w = 0.0;
                    last_break_byte = None;
                }
            }
            cur.push(ch);
            cur_w += cw;
            if ch.is_whitespace() || matches!(ch, '/' | '-' | '—' | ',' | ';' | ':') || is_cjk_glyph(ch) {
                last_break_byte = Some((cur.len(), cur_w));
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Emits mixed Latin (`Helvetica` / `Helvetica-Bold`) and embedded subsetted TrueType CJK (`/F3`) segments
/// on a single baseline with exact proportional horizontal advancement!
#[allow(clippy::too_many_arguments)]
fn emit_dual_font_pdf_text(
    stream_buf: &mut String,
    start_x: f64,
    y: f64,
    size: f64,
    bold: bool,
    text: &str,
    color_rgb: (f64, f64, f64),
    cjk_face: Option<&SystemCjkTtf>,
) {
    let latin_font = if bold { "/F2" } else { "/F1" };
    let mut cur_x = start_x;
    let mut chars = text.chars().peekable();

    while let Some(&first_ch) = chars.peek() {
        let run_is_cjk = is_cjk_glyph(first_ch);
        if run_is_cjk {
            let mut hex_cids = String::new();
            let mut run_w = 0.0;
            while let Some(&ch) = chars.peek() {
                if !is_cjk_glyph(ch) {
                    break;
                }
                chars.next();
                if let Some(face) = cjk_face {
                    let gid = face.lookup_gid(ch);
                    hex_cids.push_str(&format!("{:04X}", gid));
                } else {
                    let mut ubuf = [0u16; 2];
                    for &u in ch.encode_utf16(&mut ubuf).iter() {
                        let b = u.to_be_bytes();
                        hex_cids.push_str(&format!("{:02X}{:02X}", b[0], b[1]));
                    }
                }
                run_w += size;
            }
            stream_buf.push_str(&format!(
                "BT {:.3} {:.3} {:.3} rg /F3 {:.2} Tf 1 0 0 1 {:.2} {:.2} Tm <{}> Tj ET\n",
                color_rgb.0, color_rgb.1, color_rgb.2, size, cur_x, y, hex_cids
            ));
            cur_x += run_w;
        } else {
            let mut win_bytes = Vec::new();
            while let Some(&ch) = chars.peek() {
                if is_cjk_glyph(ch) {
                    break;
                }
                chars.next();
                push_winansi_bytes(ch, &mut win_bytes);
            }
            let run_w: f64 = win_bytes
                .iter()
                .map(|&b| winansi_byte_em_width(b, bold) * size)
                .sum();
            let hex_latin: String = win_bytes.iter().map(|b| format!("{:02X}", b)).collect();
            stream_buf.push_str(&format!(
                "BT {:.3} {:.3} {:.3} rg {} {:.2} Tf 1 0 0 1 {:.2} {:.2} Tm <{}> Tj ET\n",
                color_rgb.0, color_rgb.1, color_rgb.2, latin_font, size, cur_x, y, hex_latin
            ));
            cur_x += run_w;
        }
    }
}

fn build_gid_to_unicode_cmap(gid_to_char: &BTreeMap<u16, char>) -> Vec<u8> {
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let items: Vec<(u16, char)> = gid_to_char.iter().map(|(&g, &c)| (g, c)).collect();
    for chunk in items.chunks(80) {
        s.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for &(gid, ch) in chunk {
            let mut ubuf = [0u16; 2];
            let enc = ch.encode_utf16(&mut ubuf);
            let mut hex_u = String::new();
            for &u in enc.iter() {
                hex_u.push_str(&format!("{:04X}", u));
            }
            s.push_str(&format!("<{:04X}> <{}>\n", gid, hex_u));
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend");
    s.into_bytes()
}

// =============================================================================
// Pure-Rust System TrueType CJK Loader & Dynamic Glyph Subsetter (~45 KB output!)
// =============================================================================

static SYSTEM_CJK_TTF: Lazy<Option<SystemCjkTtf>> = Lazy::new(load_system_cjk_ttf);

struct SystemCjkTtf {
    raw: Vec<u8>,
    tables: BTreeMap<[u8; 4], (usize, usize)>,
    num_glyphs: usize,
    index_to_loc_format: i16,
    cmap_subtable_off: usize,
    cmap_format: u16,
}

fn load_system_cjk_ttf() -> Option<SystemCjkTtf> {
    let candidates: &[&str] = &[
        // macOS standard TrueType CJK fonts
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
        // Windows standard TrueType CJK fonts
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        // Linux standard CJK fonts
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            if let Some(parsed) = SystemCjkTtf::parse(bytes) {
                if parsed.lookup_gid('中') != 0 {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

impl SystemCjkTtf {
    fn parse(raw: Vec<u8>) -> Option<Self> {
        if raw.len() < 32 {
            return None;
        }
        let dir_off = if &raw[0..4] == b"ttcf" {
            u32::from_be_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize
        } else {
            0usize
        };
        if dir_off + 12 > raw.len() {
            return None;
        }
        let sfnt_ver = &raw[dir_off..dir_off + 4];
        // Must be TrueType outlines (`0x00010000` or `true`), not CFF `OTTO`
        if sfnt_ver != [0, 1, 0, 0] && sfnt_ver != b"true" {
            return None;
        }
        let num_tables = u16::from_be_bytes([raw[dir_off + 4], raw[dir_off + 5]]) as usize;
        let mut tables = BTreeMap::new();
        for i in 0..num_tables {
            let base = dir_off + 12 + i * 16;
            if base + 16 > raw.len() {
                return None;
            }
            let tag = [raw[base], raw[base + 1], raw[base + 2], raw[base + 3]];
            let off = u32::from_be_bytes([raw[base + 8], raw[base + 9], raw[base + 10], raw[base + 11]]) as usize;
            let len = u32::from_be_bytes([raw[base + 12], raw[base + 13], raw[base + 14], raw[base + 15]]) as usize;
            if off + len <= raw.len() {
                tables.insert(tag, (off, len));
            }
        }

        let &(head_off, head_len) = tables.get(b"head")?;
        let &(maxp_off, maxp_len) = tables.get(b"maxp")?;
        let &(cmap_off, cmap_len) = tables.get(b"cmap")?;
        let _ = tables.get(b"loca")?;
        let _ = tables.get(b"glyf")?;
        let _ = tables.get(b"hhea")?;
        let _ = tables.get(b"hmtx")?;
        if head_len < 54 || maxp_len < 6 || cmap_len < 8 {
            return None;
        }

        let num_glyphs = u16::from_be_bytes([raw[maxp_off + 4], raw[maxp_off + 5]]) as usize;
        let index_to_loc_format = i16::from_be_bytes([raw[head_off + 50], raw[head_off + 51]]);

        // Find best Unicode `cmap` subtable (prefer Format 12, then Format 4)
        let num_sub = u16::from_be_bytes([raw[cmap_off + 2], raw[cmap_off + 3]]) as usize;
        let mut best_f12: Option<usize> = None;
        let mut best_f4: Option<usize> = None;
        for i in 0..num_sub {
            let rec = cmap_off + 4 + i * 8;
            if rec + 8 > cmap_off + cmap_len {
                break;
            }
            let plat = u16::from_be_bytes([raw[rec], raw[rec + 1]]);
            let enc = u16::from_be_bytes([raw[rec + 2], raw[rec + 3]]);
            let rel_off = u32::from_be_bytes([raw[rec + 4], raw[rec + 5], raw[rec + 6], raw[rec + 7]]) as usize;
            let abs_off = cmap_off + rel_off;
            if abs_off + 6 > raw.len() {
                continue;
            }
            let fmt = u16::from_be_bytes([raw[abs_off], raw[abs_off + 1]]);
            let is_unicode = plat == 0 || (plat == 3 && (enc == 1 || enc == 10));
            if is_unicode && fmt == 12 && best_f12.is_none() {
                best_f12 = Some(abs_off);
            } else if is_unicode && fmt == 4 && best_f4.is_none() {
                best_f4 = Some(abs_off);
            }
        }

        let (cmap_subtable_off, cmap_format) = if let Some(off12) = best_f12 {
            (off12, 12)
        } else if let Some(off4) = best_f4 {
            (off4, 4)
        } else {
            return None;
        };

        Some(Self {
            raw,
            tables,
            num_glyphs,
            index_to_loc_format,
            cmap_subtable_off,
            cmap_format,
        })
    }

    fn lookup_gid(&self, ch: char) -> u16 {
        let cp = ch as u32;
        let sub = &self.raw[self.cmap_subtable_off..];
        if self.cmap_format == 12 {
            if sub.len() < 16 {
                return 0;
            }
            let n_groups = u32::from_be_bytes([sub[12], sub[13], sub[14], sub[15]]) as usize;
            let mut lo = 0usize;
            let mut hi = n_groups;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = 16 + mid * 12;
                if g + 12 > sub.len() {
                    return 0;
                }
                let start_c = u32::from_be_bytes([sub[g], sub[g + 1], sub[g + 2], sub[g + 3]]);
                let end_c = u32::from_be_bytes([sub[g + 4], sub[g + 5], sub[g + 6], sub[g + 7]]);
                if cp < start_c {
                    hi = mid;
                } else if cp > end_c {
                    lo = mid + 1;
                } else {
                    let start_gid = u32::from_be_bytes([sub[g + 8], sub[g + 9], sub[g + 10], sub[g + 11]]);
                    return (start_gid + (cp - start_c)) as u16;
                }
            }
            0
        } else if self.cmap_format == 4 && cp <= 0xFFFF {
            if sub.len() < 16 {
                return 0;
            }
            let seg_count = (u16::from_be_bytes([sub[6], sub[7]]) as usize) / 2;
            let end_base = 14usize;
            let start_base = 16 + seg_count * 2;
            let delta_base = 16 + seg_count * 4;
            let range_base = 16 + seg_count * 6;
            if range_base + seg_count * 2 > sub.len() {
                return 0;
            }
            let cp16 = cp as u16;
            for s in 0..seg_count {
                let end_c = u16::from_be_bytes([sub[end_base + s * 2], sub[end_base + s * 2 + 1]]);
                if cp16 > end_c {
                    continue;
                }
                let start_c = u16::from_be_bytes([sub[start_base + s * 2], sub[start_base + s * 2 + 1]]);
                if cp16 < start_c {
                    return 0;
                }
                let delta = i16::from_be_bytes([sub[delta_base + s * 2], sub[delta_base + s * 2 + 1]]) as i32;
                let roff = u16::from_be_bytes([sub[range_base + s * 2], sub[range_base + s * 2 + 1]]) as usize;
                if roff == 0 {
                    return ((cp16 as i32 + delta) & 0xFFFF) as u16;
                }
                let idx_pos = range_base + s * 2 + roff + ((cp16 - start_c) as usize) * 2;
                if idx_pos + 2 > sub.len() {
                    return 0;
                }
                let g = u16::from_be_bytes([sub[idx_pos], sub[idx_pos + 1]]);
                if g == 0 {
                    return 0;
                }
                return ((g as i32 + delta) & 0xFFFF) as u16;
            }
            0
        } else {
            0
        }
    }

    fn glyph_range(&self, gid: usize) -> Option<(usize, usize)> {
        if gid >= self.num_glyphs {
            return None;
        }
        let &(loca_off, loca_len) = self.tables.get(b"loca")?;
        let &(_, glyf_len) = self.tables.get(b"glyf")?;
        let loca = &self.raw[loca_off..loca_off + loca_len];
        let (s, e) = if self.index_to_loc_format == 0 {
            if (gid + 2) * 2 > loca.len() {
                return None;
            }
            let a = (u16::from_be_bytes([loca[gid * 2], loca[gid * 2 + 1]]) as usize) * 2;
            let b = (u16::from_be_bytes([loca[(gid + 1) * 2], loca[(gid + 1) * 2 + 1]]) as usize) * 2;
            (a, b)
        } else {
            if (gid + 2) * 4 > loca.len() {
                return None;
            }
            let a = u32::from_be_bytes([loca[gid * 4], loca[gid * 4 + 1], loca[gid * 4 + 2], loca[gid * 4 + 3]]) as usize;
            let b = u32::from_be_bytes([
                loca[(gid + 1) * 4],
                loca[(gid + 1) * 4 + 1],
                loca[(gid + 1) * 4 + 2],
                loca[(gid + 1) * 4 + 3],
            ]) as usize;
            (a, b)
        };
        if s <= e && e <= glyf_len {
            Some((s, e))
        } else {
            None
        }
    }

    /// Builds a valid, self-contained TrueType `.ttf` binary (~35–80 KB) keeping ONLY `used_gids`
    /// (plus `.notdef` GID 0 and any referenced composite component glyphs)!
    fn build_subset_ttf(&self, used_gids: &BTreeSet<u16>) -> Vec<u8> {
        let &(glyf_off, _) = self.tables.get(b"glyf").unwrap();
        let mut keep: BTreeSet<u16> = used_gids.clone();
        keep.insert(0);

        // Recursively expand composite glyphs (`numberOfContours < 0`)
        let mut queue: Vec<u16> = keep.iter().copied().collect();
        while let Some(gid) = queue.pop() {
            let Some((s, e)) = self.glyph_range(gid as usize) else {
                continue;
            };
            if e - s < 10 {
                continue;
            }
            let gslice = &self.raw[glyf_off + s..glyf_off + e];
            let n_contours = i16::from_be_bytes([gslice[0], gslice[1]]);
            if n_contours < 0 {
                let mut pos = 10usize;
                while pos + 4 <= gslice.len() {
                    let flags = u16::from_be_bytes([gslice[pos], gslice[pos + 1]]);
                    let comp_gid = u16::from_be_bytes([gslice[pos + 2], gslice[pos + 3]]);
                    if keep.insert(comp_gid) {
                        queue.push(comp_gid);
                    }
                    pos += 4;
                    pos += if flags & 0x0001 != 0 { 4 } else { 2 };
                    if flags & 0x0008 != 0 {
                        pos += 2;
                    } else if flags & 0x0040 != 0 {
                        pos += 4;
                    } else if flags & 0x0080 != 0 {
                        pos += 8;
                    }
                    if flags & 0x0020 == 0 {
                        break;
                    }
                }
            }
        }

        let mut new_glyf: Vec<u8> = Vec::with_capacity(keep.len() * 160);
        let mut new_loca: Vec<u8> = Vec::with_capacity((self.num_glyphs + 1) * 4);
        for gid in 0..self.num_glyphs {
            new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
            if keep.contains(&(gid as u16)) {
                if let Some((s, e)) = self.glyph_range(gid) {
                    if e > s {
                        new_glyf.extend_from_slice(&self.raw[glyf_off + s..glyf_off + e]);
                        while new_glyf.len() % 4 != 0 {
                            new_glyf.push(0);
                        }
                    }
                }
            }
        }
        new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
        if new_glyf.is_empty() {
            new_glyf.extend_from_slice(&[0, 0, 0, 0]);
        }

        let &(head_off, head_len) = self.tables.get(b"head").unwrap();
        let mut new_head = self.raw[head_off..head_off + head_len].to_vec();
        new_head[8..12].copy_from_slice(&[0, 0, 0, 0]);
        new_head[50..52].copy_from_slice(&1i16.to_be_bytes()); // Long 32-bit `loca`

        let wanted_tags: &[[u8; 4]] = &[
            *b"cvt ",
            *b"fpgm",
            *b"glyf",
            *b"head",
            *b"hhea",
            *b"hmtx",
            *b"loca",
            *b"maxp",
            *b"prep",
        ];
        let mut out_tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        for tag in wanted_tags {
            match tag {
                b"glyf" => out_tables.push((*tag, new_glyf.clone())),
                b"loca" => out_tables.push((*tag, new_loca.clone())),
                b"head" => out_tables.push((*tag, new_head.clone())),
                other => {
                    if let Some(&(off, len)) = self.tables.get(other) {
                        out_tables.push((*other, self.raw[off..off + len].to_vec()));
                    }
                }
            }
        }

        let n_tabs = out_tables.len() as u16;
        let mut entry_sel = 0u16;
        let mut pow2 = 1u16;
        while pow2 * 2 <= n_tabs {
            pow2 *= 2;
            entry_sel += 1;
        }
        let search_range = pow2 * 16;
        let range_shift = n_tabs * 16 - search_range;

        let mut ttf = Vec::with_capacity(65536);
        ttf.extend_from_slice(&[0, 1, 0, 0]);
        ttf.extend_from_slice(&n_tabs.to_be_bytes());
        ttf.extend_from_slice(&search_range.to_be_bytes());
        ttf.extend_from_slice(&entry_sel.to_be_bytes());
        ttf.extend_from_slice(&range_shift.to_be_bytes());

        let mut cur_off = 12 + (out_tables.len() * 16);
        let mut table_payloads = Vec::new();
        for (tag, data) in out_tables {
            let orig_len = data.len() as u32;
            let mut padded = data;
            while padded.len() % 4 != 0 {
                padded.push(0);
            }
            let mut csum = 0u32;
            for chunk in padded.chunks_exact(4) {
                csum = csum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            ttf.extend_from_slice(&tag);
            ttf.extend_from_slice(&csum.to_be_bytes());
            ttf.extend_from_slice(&(cur_off as u32).to_be_bytes());
            ttf.extend_from_slice(&orig_len.to_be_bytes());
            cur_off += padded.len();
            table_payloads.push(padded);
        }
        for p in table_payloads {
            ttf.extend_from_slice(&p);
        }
        ttf
    }
}

#[cfg(test)]
mod v050_report_tests {
    use super::*;

    #[test]
    fn test_english_report_has_zero_chinese_leakage() {
        let mut raw_fields = BTreeMap::new();
        raw_fields.insert("title".to_string(), "Sample Paper".to_string());
        raw_fields.insert("year".to_string(), "2020".to_string());
        let entry = EntryVerificationResult {
            entry_id: "run_1:1".to_string(),
            ordinal: 1,
            bibkey: "sample2020".to_string(),
            raw_entry_type: "article".to_string(),
            resource_category: ResourceCategory::JournalPaper,
            start_line: 1,
            end_line: 5,
            raw_bibtex: "@article{sample2020, title={Sample Paper}, year={2020}}".to_string(),
            parse_ok: true,
            parse_errors: Vec::new(),
            raw_fields: raw_fields.clone(),
            normalized_fields: raw_fields,
            extracted_ids: ExtractedIds::default(),
            stage: "FINISHED".to_string(),
            existence: ExistenceStatus::Confirmed,
            coverage: CoverageStatus::Complete,
            primary_status: PrimaryStatus::Error,
            eval_bucket: EvaluationBucket::FieldIssue,
            adjudicated_by: AdjudicatedBy::Rule,
            missing_core: vec!["author".to_string()],
            missing_optional: Vec::new(),
            partial_fields: Vec::new(),
            incorrect_fields: vec!["year".to_string()],
            disputed_fields: Vec::new(),
            unknown_fields: Vec::new(),
            cited_version_id: Some("doi:10.1000/xyz".to_string()),
            preferred_version_id: Some("doi:10.1000/xyz".to_string()),
            formal_version_id: Some("doi:10.1000/xyz".to_string()),
            latest_version_id: Some("doi:10.1000/xyz".to_string()),
            human_choice_id: None,
            review_state: ReviewState::Pending,
            needs_review: true,
            must_disambiguate: false,
            basis_changed: false,
            version_search_status: "NOT_APPLICABLE".to_string(),
            reason_codes: Vec::new(),
            recommended_actions: vec!["文件内重复引用：与 #2 (dup2020) 指向同一文献版本".to_string()],
            tags: vec!["DUPLICATE_ENTRY".to_string()],
            versions: Vec::new(),
            version_links: Vec::new(),
            fields: vec![
                FieldComparison {
                    field: "author".to_string(),
                    raw: None,
                    normalized: None,
                    reference_value: Some("Doe, Jane".to_string()),
                    preferred_value: None,
                    status: FieldStatus::MissingCore,
                    severity: FieldSeverity::Warning,
                    author_diffs: Vec::new(),
                    evidence_ids: Vec::new(),
                    reason: "缺少要求完整的必填字段 `author`。".to_string(),
                    suggestion: None,
                },
                FieldComparison {
                    field: "year".to_string(),
                    raw: Some("2020".to_string()),
                    normalized: Some("2020".to_string()),
                    reference_value: Some("2021".to_string()),
                    preferred_value: None,
                    status: FieldStatus::Incorrect,
                    severity: FieldSeverity::Error,
                    author_diffs: Vec::new(),
                    evidence_ids: Vec::new(),
                    reason: "年份不符".to_string(),
                    suggestion: None,
                },
            ],
            conflicts: Vec::new(),
            evidence: Vec::new(),
            attempts: Vec::new(),
            errata_state: EntryErrataState::default(),
        };

        let probs_en = collect_entry_problem_lines(&entry, true);
        assert!(!probs_en.is_empty());
        for (line, _) in &probs_en {
            assert!(
                !line.chars().any(is_cjk_glyph),
                "English problem line leaked CJK: {}",
                line
            );
        }

        let snap = RunReportSnapshot {
            overview: RunOverview {
                run_id: "run_1".to_string(),
                parent_run_id: None,
                is_sample: false,
                file_name: "refs.bib".to_string(),
                file_path: None,
                file_sha256: "abc".to_string(),
                file_encoding: "UTF-8".to_string(),
                status: "COMPLETED".to_string(),
                current_stage: "COMPLETED".to_string(),
                revision: 1,
                rules_version: "2.1.0".to_string(),
                app_version: "0.5.0".to_string(),
                language: "en-US".to_string(),
                counts: RunProgressCounts::default(),
                frozen_sources: None,
                directives: Vec::new(),
                warnings: Vec::new(),
                created_at: "2026-12-25T00:00:00Z".to_string(),
                started_at: None,
                finished_at: None,
                updated_at: "2026-12-25T00:00:00Z".to_string(),
            },
            is_partial: true,
            exported_at: "2026-12-25T15:50:00Z".to_string(),
            scope: "ALL".to_string(),
            filter_description: None,
            full_total_entries: 1,
            exported_entries_count: 1,
            provider_summary: BTreeMap::new(),
            entries: vec![entry],
            duplicate_groups: Vec::new(),
            decisions: Vec::new(),
        };

        let print_html_en = render_swiss_summary_print_html(&snap).unwrap();
        assert!(
            !print_html_en.chars().any(is_cjk_glyph),
            "English print HTML leaked CJK characters"
        );
        let pdf_en = render_vector_pdf_bytes(&snap).unwrap();
        assert!(pdf_en.starts_with(b"%PDF-1.5"));

        // Verify `.tex` `\cite` key replacement checklist distinguishes different-key vs identical-key duplicate merges!
        let mut kept = snap.entries[0].clone();
        kept.entry_id = "run_1:1".to_string();
        kept.ordinal = 1;
        kept.bibkey = "starnini2027opinion".to_string();
        kept.errata_state = EntryErrataState {
            handled: true,
            mode: "KEEP_ORIGINAL".to_string(),
            ..Default::default()
        };

        let mut merged_diff_key = kept.clone();
        merged_diff_key.entry_id = "run_1:2".to_string();
        merged_diff_key.ordinal = 2;
        merged_diff_key.bibkey = "starnini2025opinion".to_string();
        merged_diff_key.errata_state = EntryErrataState {
            handled: true,
            mode: "MERGE_DUPLICATE_DELETE".to_string(),
            merged_into_bibkey: Some("starnini2027opinion".to_string()),
            ..Default::default()
        };

        let mut merged_same_key = kept.clone();
        merged_same_key.entry_id = "run_1:3".to_string();
        merged_same_key.ordinal = 3;
        merged_same_key.bibkey = "starnini2027opinion".to_string();
        merged_same_key.errata_state = EntryErrataState {
            handled: true,
            mode: "MERGE_DUPLICATE_DELETE".to_string(),
            merged_into_bibkey: Some("starnini2027opinion".to_string()),
            ..Default::default()
        };

        let all_three = vec![kept, merged_diff_key, merged_same_key];
        let impact = compute_tex_citation_impact(&all_three);
        assert_eq!(
            impact.key_replacements,
            vec![(
                2,
                "starnini2025opinion".to_string(),
                "starnini2027opinion".to_string()
            )]
        );
        assert_eq!(impact.same_key_merges_count, 1);

        let mut snap_merge_en = snap.clone();
        snap_merge_en.entries = all_three.clone();
        let html_merge_en = render_swiss_summary_print_html(&snap_merge_en).unwrap();
        assert!(html_merge_en.contains("starnini2025opinion"));
        assert!(html_merge_en.contains("starnini2027opinion"));
        assert!(
            !html_merge_en.chars().any(is_cjk_glyph),
            "English merge checklist leaked CJK!"
        );

        let mut snap_merge_zh = snap;
        snap_merge_zh.overview.language = "zh-CN".to_string();
        snap_merge_zh.entries = all_three;
        let html_merge_zh = render_swiss_summary_print_html(&snap_merge_zh).unwrap();
        assert!(html_merge_zh.contains("正文引用键同步修改清单"));
        assert!(html_merge_zh.contains("starnini2025opinion"));
        assert!(html_merge_zh.contains("同名 <code>BibKey</code> 重复项合并"));
        let pdf_zh = render_vector_pdf_bytes(&snap_merge_zh).unwrap();
        assert!(pdf_zh.starts_with(b"%PDF-1.5"));
    }
}
