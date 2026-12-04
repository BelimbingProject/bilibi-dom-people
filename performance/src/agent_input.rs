//! Operation inputs for performance writes. Schemas accept the values the page
//! already holds; the facade rechecks dates, reach and workflow rules.
use crate::{
    DefinitionInput, DescriptionInput, ObservationCorrection, ObservationInput, ProfileLink,
    ReviewCorrection, ReviewInput, TargetAmendment, TargetInput,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

fn object(required: &[&str], properties: &[(&str, Value)]) -> Value {
    let mut fields = Map::new();
    for (name, schema) in properties {
        fields.insert((*name).into(), schema.clone());
    }
    json!({
        "type": "object",
        "required": required,
        "properties": fields,
    })
}
fn string() -> Value {
    json!({"type": "string"})
}
fn integer() -> Value {
    json!({"type": "integer"})
}
fn nullable_string() -> Value {
    json!({"type": "string", "nullable": true})
}
fn company() -> (&'static str, Value) {
    ("company_id", integer())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DescriptionBody {
    pub(super) company_id: i64,
    code: String,
    version: i32,
    position_id: i64,
    position_version: i32,
    effective_from: String,
    #[serde(default)]
    effective_to: Option<String>,
    purpose: String,
    responsibilities: String,
    duties: String,
    authority: String,
    qualifications: String,
    #[serde(default)]
    competency_links: Vec<ProfileLink>,
}
impl DescriptionBody {
    pub(super) fn input(&self) -> DescriptionInput {
        DescriptionInput {
            code: self.code.clone(),
            version: self.version,
            position_id: self.position_id,
            position_version: self.position_version,
            effective_from: self.effective_from.clone(),
            effective_to: self.effective_to.clone(),
            purpose: self.purpose.clone(),
            responsibilities: self.responsibilities.clone(),
            duties: self.duties.clone(),
            authority: self.authority.clone(),
            qualifications: self.qualifications.clone(),
            competency_links: self.competency_links.clone(),
        }
    }
}
pub(super) fn description_schema() -> Value {
    object(
        &[
            "company_id",
            "code",
            "version",
            "position_id",
            "position_version",
            "effective_from",
            "purpose",
            "responsibilities",
            "duties",
            "authority",
            "qualifications",
            "competency_links",
        ],
        &[
            company(),
            ("code", string()),
            ("version", integer()),
            ("position_id", integer()),
            ("position_version", integer()),
            ("effective_from", string()),
            ("effective_to", nullable_string()),
            ("purpose", string()),
            ("responsibilities", string()),
            ("duties", string()),
            ("authority", string()),
            ("qualifications", string()),
            (
                "competency_links",
                json!({
                    "type": "array",
                    "items": object(&["id", "version"], &[("id", integer()), ("version", integer())])
                }),
            ),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DefinitionBody {
    pub(super) company_id: i64,
    code: String,
    version: i32,
    name: String,
    purpose: String,
    unit: String,
    measure: String,
    source_reference: String,
    calculation_version: String,
    direction: String,
    #[serde(default)]
    rubric: Option<String>,
    precision: i32,
    interpretation: String,
}
impl DefinitionBody {
    pub(super) fn input(&self) -> DefinitionInput {
        DefinitionInput {
            code: self.code.clone(),
            version: self.version,
            name: self.name.clone(),
            purpose: self.purpose.clone(),
            unit: self.unit.clone(),
            measure: self.measure.clone(),
            source_reference: self.source_reference.clone(),
            calculation_version: self.calculation_version.clone(),
            direction: self.direction.clone(),
            rubric: self.rubric.clone(),
            precision: self.precision,
            interpretation: self.interpretation.clone(),
        }
    }
}
pub(super) fn definition_schema() -> Value {
    object(
        &[
            "company_id",
            "code",
            "version",
            "name",
            "purpose",
            "unit",
            "measure",
            "source_reference",
            "calculation_version",
            "direction",
            "precision",
            "interpretation",
        ],
        &[
            company(),
            ("code", string()),
            ("version", integer()),
            ("name", string()),
            ("purpose", string()),
            ("unit", string()),
            ("measure", string()),
            ("source_reference", string()),
            ("calculation_version", string()),
            ("direction", string()),
            ("rubric", nullable_string()),
            ("precision", integer()),
            ("interpretation", string()),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetBody {
    pub(super) company_id: i64,
    definition_id: i64,
    employee_id: i64,
    target: String,
    period_start: String,
    period_end: String,
    effective_from: String,
    confidential: bool,
}
impl TargetBody {
    pub(super) fn input(&self) -> TargetInput {
        TargetInput {
            definition_id: self.definition_id,
            employee_id: self.employee_id,
            target: self.target.clone(),
            period_start: self.period_start.clone(),
            period_end: self.period_end.clone(),
            effective_from: self.effective_from.clone(),
            confidential: self.confidential,
        }
    }
}
pub(super) fn target_schema() -> Value {
    object(
        &[
            "company_id",
            "definition_id",
            "employee_id",
            "target",
            "period_start",
            "period_end",
            "effective_from",
            "confidential",
        ],
        &[
            company(),
            ("definition_id", integer()),
            ("employee_id", integer()),
            ("target", string()),
            ("period_start", string()),
            ("period_end", string()),
            ("effective_from", string()),
            ("confidential", json!({"type": "boolean"})),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AmendBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
    target: String,
    effective_from: String,
    change_reason: String,
}
impl AmendBody {
    pub(super) fn input(&self) -> TargetAmendment {
        TargetAmendment {
            target: self.target.clone(),
            effective_from: self.effective_from.clone(),
            change_reason: self.change_reason.clone(),
        }
    }
}
pub(super) fn amend_schema() -> Value {
    object(
        &[
            "company_id",
            "id",
            "target",
            "effective_from",
            "change_reason",
        ],
        &[
            company(),
            ("id", integer()),
            ("target", string()),
            ("effective_from", string()),
            ("change_reason", string()),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
}
pub(super) fn id_schema() -> Value {
    object(&["company_id", "id"], &[company(), ("id", integer())])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NoteBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
    pub(super) note: String,
}
pub(super) fn note_schema() -> Value {
    object(
        &["company_id", "id", "note"],
        &[company(), ("id", integer()), ("note", string())],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ObservationBody {
    pub(super) company_id: i64,
    employee_id: i64,
    window_start: String,
    window_end: String,
    evidence: String,
    source_reference: String,
    source_version: String,
}
impl ObservationBody {
    pub(super) fn input(&self) -> ObservationInput {
        ObservationInput {
            employee_id: self.employee_id,
            window_start: self.window_start.clone(),
            window_end: self.window_end.clone(),
            evidence: self.evidence.clone(),
            source_reference: self.source_reference.clone(),
            source_version: self.source_version.clone(),
        }
    }
}
pub(super) fn observation_schema() -> Value {
    object(
        &[
            "company_id",
            "employee_id",
            "window_start",
            "window_end",
            "evidence",
            "source_reference",
            "source_version",
        ],
        &[
            company(),
            ("employee_id", integer()),
            ("window_start", string()),
            ("window_end", string()),
            ("evidence", string()),
            ("source_reference", string()),
            ("source_version", string()),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ObservationCorrectionBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
    evidence: String,
    source_version: String,
    change_reason: String,
}
impl ObservationCorrectionBody {
    pub(super) fn input(&self) -> ObservationCorrection {
        ObservationCorrection {
            evidence: self.evidence.clone(),
            source_version: self.source_version.clone(),
            change_reason: self.change_reason.clone(),
        }
    }
}
pub(super) fn observation_correction_schema() -> Value {
    object(
        &[
            "company_id",
            "id",
            "evidence",
            "source_version",
            "change_reason",
        ],
        &[
            company(),
            ("id", integer()),
            ("evidence", string()),
            ("source_version", string()),
            ("change_reason", string()),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewBody {
    pub(super) company_id: i64,
    employee_id: i64,
    description_id: i64,
    period_start: String,
    period_end: String,
    cutoff_at: String,
    outcome: String,
    rationale: String,
    #[serde(default)]
    observation_ids: Vec<i64>,
    #[serde(default)]
    target_ids: Vec<i64>,
}
impl ReviewBody {
    pub(super) fn input(&self) -> ReviewInput {
        ReviewInput {
            employee_id: self.employee_id,
            description_id: self.description_id,
            period_start: self.period_start.clone(),
            period_end: self.period_end.clone(),
            cutoff_at: self.cutoff_at.clone(),
            outcome: self.outcome.clone(),
            rationale: self.rationale.clone(),
            observation_ids: self.observation_ids.clone(),
            target_ids: self.target_ids.clone(),
        }
    }
}
pub(super) fn review_schema() -> Value {
    let ids = json!({"type": "array", "items": {"type": "integer"}});
    object(
        &[
            "company_id",
            "employee_id",
            "description_id",
            "period_start",
            "period_end",
            "cutoff_at",
            "outcome",
            "rationale",
            "observation_ids",
            "target_ids",
        ],
        &[
            company(),
            ("employee_id", integer()),
            ("description_id", integer()),
            ("period_start", string()),
            ("period_end", string()),
            ("cutoff_at", string()),
            ("outcome", string()),
            ("rationale", string()),
            ("observation_ids", ids.clone()),
            ("target_ids", ids),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewCorrectionBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
    description_id: i64,
    #[serde(default)]
    cutoff_at: Option<String>,
    outcome: String,
    rationale: String,
    change_reason: String,
    #[serde(default)]
    observation_ids: Vec<i64>,
    #[serde(default)]
    target_ids: Vec<i64>,
}
impl ReviewCorrectionBody {
    pub(super) fn input(&self) -> ReviewCorrection {
        ReviewCorrection {
            description_id: self.description_id,
            cutoff_at: self.cutoff_at.clone(),
            outcome: self.outcome.clone(),
            rationale: self.rationale.clone(),
            change_reason: self.change_reason.clone(),
            observation_ids: self.observation_ids.clone(),
            target_ids: self.target_ids.clone(),
        }
    }
}
pub(super) fn review_correction_schema() -> Value {
    let ids = json!({"type": "array", "items": {"type": "integer"}});
    object(
        &[
            "company_id",
            "id",
            "description_id",
            "outcome",
            "rationale",
            "change_reason",
            "observation_ids",
            "target_ids",
        ],
        &[
            company(),
            ("id", integer()),
            ("description_id", integer()),
            ("cutoff_at", nullable_string()),
            ("outcome", string()),
            ("rationale", string()),
            ("change_reason", string()),
            ("observation_ids", ids.clone()),
            ("target_ids", ids),
        ],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResponseBody {
    pub(super) company_id: i64,
    pub(super) id: i64,
    pub(super) response: String,
}
pub(super) fn response_schema() -> Value {
    object(
        &["company_id", "id", "response"],
        &[company(), ("id", integer()), ("response", string())],
    )
}
