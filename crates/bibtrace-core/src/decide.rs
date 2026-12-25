use crate::models::{
    ConflictRecord, ConflictState, CoverageStatus, EvaluationBucket, ExistenceStatus,
    PrimaryStatus, ResourceCategory, ReviewState,
};
use crate::verify::FieldVerificationSummary;

pub struct DecisionVerdict {
    pub primary_status: PrimaryStatus,
    pub eval_bucket: EvaluationBucket,
    pub review_state: ReviewState,
    pub needs_review: bool,
    pub tags: Vec<String>,
    pub recommended_actions: Vec<String>,
}

/// Pure-function decision & `primary_status` + converged 5+1 `EvaluationBucket` engine.
/// Never performs network I/O; reads only structured verification snapshots.
pub fn compute_verdict(
    parse_ok: bool,
    cancelled: bool,
    resource_category: ResourceCategory,
    existence: ExistenceStatus,
    coverage: CoverageStatus,
    cited_version_id: Option<&str>,
    preferred_version_id: Option<&str>,
    formal_version_id: Option<&str>,
    version_search_status: &str,
    must_disambiguate: bool,
    recovered_title_from_id: bool,
    field_summary: &FieldVerificationSummary,
    conflicts: &[ConflictRecord],
    custom_required_mode: bool,
) -> DecisionVerdict {
    if !parse_ok {
        return DecisionVerdict {
            primary_status: PrimaryStatus::ParseError,
            eval_bucket: EvaluationBucket::SystemError,
            review_state: ReviewState::Pending,
            needs_review: true,
            tags: vec!["PARSE_ERROR".to_string(), "NEEDS_REVIEW".to_string()],
            recommended_actions: vec!["修复原始 .bib 语法错误后重新核验".to_string()],
        };
    }

    if cancelled {
        return DecisionVerdict {
            primary_status: PrimaryStatus::Cancelled,
            eval_bucket: EvaluationBucket::SystemError,
            review_state: ReviewState::NotRequired,
            needs_review: false,
            tags: vec!["CANCELLED".to_string()],
            recommended_actions: Vec::new(),
        };
    }

    if matches!(resource_category, ResourceCategory::Webpage) && existence == ExistenceStatus::NotChecked {
        let bucket = if !field_summary.missing_core.is_empty() || !field_summary.incorrect_fields.is_empty() {
            EvaluationBucket::FieldIssue
        } else {
            EvaluationBucket::Pass
        };
        return DecisionVerdict {
            primary_status: PrimaryStatus::Unsupported,
            eval_bucket: bucket,
            review_state: ReviewState::NotRequired,
            needs_review: false,
            tags: vec!["UNSUPPORTED".to_string()],
            recommended_actions: vec!["纯网页书签条目不查学术论文库，请确认访问日期与网址有效".to_string()],
        };
    }

    let has_open_conflict = conflicts.iter().any(|c| c.state == ConflictState::Open);
    let has_auto_resolved_conflict = conflicts
        .iter()
        .any(|c| c.state == ConflictState::AutoResolved);

    let has_update_available = match (cited_version_id, preferred_version_id) {
        (Some(c), Some(p)) if c != p => true,
        _ => conflicts
            .iter()
            .any(|c| c.conflict_type == "FORMAL_VERSION_FOUND"),
    };

    // Assemble orthogonal overlay tags (an entry can appear under multiple issue filters simultaneously, Sec 6.2)
    let mut tags = Vec::new();
    let mut recommended_actions = Vec::new();

    if !field_summary.missing_core.is_empty() {
        tags.push("MISSING_CORE".to_string());
        recommended_actions.push(format!(
            "补全核心缺失字段：{}",
            field_summary.missing_core.join(", ")
        ));
    }
    if !field_summary.missing_optional.is_empty() {
        tags.push("MISSING_OPTIONAL".to_string());
    }
    if !field_summary.partial_fields.is_empty() {
        tags.push("PARTIAL_FIELD".to_string());
    }
    if !field_summary.incorrect_fields.is_empty() {
        tags.push("FIELD_ERROR".to_string());
        recommended_actions.push(format!(
            "核对并更正错误字段：{}",
            field_summary.incorrect_fields.join(", ")
        ));
    }
    if !field_summary.disputed_fields.is_empty() {
        tags.push("DISPUTED_FIELD".to_string());
    }
    if formal_version_id.is_some() && has_update_available {
        tags.push("FORMAL_VERSION_FOUND".to_string());
        recommended_actions.push("已找到正式出版版本，请确认替换为正式版或保留原预印本引用".to_string());
    } else if has_update_available {
        tags.push("UPDATE_AVAILABLE".to_string());
        recommended_actions.push("存在更新版本修订，请人工确认引用版本".to_string());
    }
    if has_auto_resolved_conflict {
        tags.push("AUTO_RESOLVED_CONFLICT".to_string());
    }
    if has_open_conflict {
        tags.push("OPEN_CONFLICT".to_string());
        recommended_actions.push("存在机器未决冲突，请查看双方证据后人工裁决".to_string());
    }
    if coverage == CoverageStatus::Partial || version_search_status == "INCOMPLETE" {
        tags.push("COVERAGE_LIMITED".to_string());
    }

    // Determine `review_state`:
    // When user opted into `custom_required_mode`, pure `INDEX_ONLY` hits (e.g. DBLP/OpenAlex/PubMed match with 0 field errors)
    // do not unnecessarily nag the user for manual review!
    let index_only_needs_review = !custom_required_mode && existence == ExistenceStatus::IndexOnly;
    let needs_review = must_disambiguate
        || has_open_conflict
        || has_update_available
        || !field_summary.incorrect_fields.is_empty()
        || index_only_needs_review
        || existence == ExistenceStatus::Ambiguous
        || recovered_title_from_id;

    let review_state = if needs_review {
        tags.push("NEEDS_REVIEW".to_string());
        ReviewState::Pending
    } else {
        ReviewState::NotRequired
    };

    // Strict 9-level waterfall for `primary_status` (preserving A01–A26 when `!custom_required_mode`):
    let is_incomplete = if custom_required_mode {
        !field_summary.missing_core.is_empty()
    } else {
        !field_summary.missing_core.is_empty()
            || !field_summary.partial_fields.is_empty()
            || coverage == CoverageStatus::Partial
            || version_search_status == "INCOMPLETE"
    };

    let primary_status = if existence == ExistenceStatus::CheckFailed || coverage == CoverageStatus::Failed {
        PrimaryStatus::CheckFailed
    } else if has_open_conflict || existence == ExistenceStatus::Ambiguous || must_disambiguate {
        PrimaryStatus::Review
    } else if !field_summary.incorrect_fields.is_empty() {
        PrimaryStatus::Error
    } else if matches!(
        existence,
        ExistenceStatus::NotFound | ExistenceStatus::InsufficientInput | ExistenceStatus::NotChecked
    ) || (existence == ExistenceStatus::IndexOnly && !custom_required_mode)
        || recovered_title_from_id
    {
        PrimaryStatus::Unverified
    } else if is_incomplete {
        PrimaryStatus::Incomplete
    } else if has_update_available {
        PrimaryStatus::UpdateAvailable
    } else {
        PrimaryStatus::Pass
    };

    let eval_bucket = derive_eval_bucket(
        primary_status,
        existence,
        review_state,
        !field_summary.missing_core.is_empty(),
        !field_summary.incorrect_fields.is_empty(),
        recovered_title_from_id,
    );

    DecisionVerdict {
        primary_status,
        eval_bucket,
        review_state,
        needs_review,
        tags,
        recommended_actions,
    }
}

pub fn derive_eval_bucket(
    primary_status: PrimaryStatus,
    existence: ExistenceStatus,
    review_state: ReviewState,
    has_missing_required: bool,
    has_field_errors: bool,
    recovered_title_from_id: bool,
) -> EvaluationBucket {
    if matches!(review_state, ReviewState::Accepted | ReviewState::KeptOriginal) {
        return EvaluationBucket::Pass;
    }
    match primary_status {
        PrimaryStatus::ParseError
        | PrimaryStatus::CheckFailed
        | PrimaryStatus::Cancelled
        | PrimaryStatus::Unsupported => EvaluationBucket::SystemError,
        PrimaryStatus::Review => EvaluationBucket::Ambiguous,
        PrimaryStatus::Error => EvaluationBucket::FieldIssue,
        PrimaryStatus::Incomplete => {
            if has_missing_required || has_field_errors {
                EvaluationBucket::FieldIssue
            } else {
                EvaluationBucket::Pass
            }
        }
        PrimaryStatus::UpdateAvailable => EvaluationBucket::VersionOrDuplicate,
        PrimaryStatus::Unverified => match existence {
            ExistenceStatus::NotFound | ExistenceStatus::InsufficientInput => {
                EvaluationBucket::NotFound
            }
            ExistenceStatus::NotChecked | ExistenceStatus::CheckFailed => {
                EvaluationBucket::SystemError
            }
            ExistenceStatus::Ambiguous => EvaluationBucket::Ambiguous,
            ExistenceStatus::IndexOnly | ExistenceStatus::Confirmed => {
                if recovered_title_from_id || has_missing_required || has_field_errors {
                    EvaluationBucket::FieldIssue
                } else {
                    EvaluationBucket::Pass
                }
            }
        },
        PrimaryStatus::Pass => EvaluationBucket::Pass,
    }
}
