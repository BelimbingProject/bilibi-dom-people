//! Payroll operation inputs. The reviewed writes live in `agent`.
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsInput {
    pub(crate) company_id: i64,
    pub(crate) country: String,
    pub(crate) currencies: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionInput {
    pub(crate) company_id: i64,
    pub(crate) code: String,
    pub(crate) name: String,
    pub(crate) effective_from: String,
    #[serde(default)]
    pub(crate) effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemInput {
    pub(crate) company_id: i64,
    pub(crate) code: String,
    pub(crate) name: String,
    pub(crate) classification_id: i64,
    pub(crate) currency: String,
    pub(crate) amount: String,
    pub(crate) effective_from: String,
    #[serde(default)]
    pub(crate) effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmployeeRateInput {
    pub(crate) company_id: i64,
    pub(crate) employee_id: i64,
    pub(crate) item_id: i64,
    pub(crate) rate: String,
    pub(crate) effective_from: String,
    #[serde(default)]
    pub(crate) effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PeriodInput {
    pub(crate) company_id: i64,
    pub(crate) code: String,
    pub(crate) starts_on: String,
    pub(crate) ends_on: String,
    pub(crate) pay_on: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MappingInput {
    pub(crate) company_id: i64,
    pub(crate) source_kind: String,
    pub(crate) source_key: String,
    pub(crate) item_id: i64,
    pub(crate) effective_from: String,
    #[serde(default)]
    pub(crate) effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttendanceInput {
    pub(crate) company_id: i64,
    pub(crate) attendance_rule_code: String,
    pub(crate) item_id: i64,
    pub(crate) effective_from: String,
    #[serde(default)]
    pub(crate) effective_to: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FreezeInput {
    pub(crate) company_id: i64,
    pub(crate) period_id: i64,
    pub(crate) currency: String,
    pub(crate) expected: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunInput {
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PayslipInput {
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
    pub(crate) employee_id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalculateInput {
    #[serde(default)]
    pub(crate) epf_choices: Vec<crate::assessment::FloorAnswer>,
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
    pub(crate) expected: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntakeInput {
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
    pub(crate) employee_id: i64,
    pub(crate) item_id: i64,
    pub(crate) source_key: String,
    pub(crate) evidence: String,
    pub(crate) on_date: String,
    pub(crate) units: String,
    pub(crate) direction: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MappedInput {
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
    pub(crate) employee_id: i64,
    pub(crate) source_kind: String,
    pub(crate) mapping_source: String,
    pub(crate) source_key: String,
    pub(crate) evidence: String,
    pub(crate) on_date: String,
    pub(crate) units: String,
    pub(crate) direction: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AllowanceInput {
    pub(crate) company_id: i64,
    pub(crate) run_id: i64,
    pub(crate) employee_id: i64,
    pub(crate) mapping_source: String,
    pub(crate) source_key: String,
    pub(crate) evidence: String,
    pub(crate) on_date: String,
    pub(crate) units: String,
    pub(crate) direction: String,
}

pub(crate) fn schedule_schema() -> Value {
    json!({"type":"object","required":["company_id","choice"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "choice":{"type":"string","description":"Profile key, wage basis, manual share scheme, EPF minimum basis, or recorded participation choice. Empty clears the selected setting."},
        "employee_id":{"type":"integer","minimum":1},
        "item_id":{"type":"integer","minimum":1},
        "setting":{"type":"string","enum":["manual_share","participation","epf_floor"]},
        "effective_on":{"type":"string","format":"date","description":"For participation, the recorded filing or effective date. Choices are opt_out, other_employer and this_employer. For epf_floor, use the first day of the wage month and choose monthly or actual."}
    }})
}
pub(crate) fn settings_schema() -> Value {
    json!({"type":"object","required":["company_id","country","currencies"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "country":{"type":"string","maxLength":100},
        "currencies":{"type":"array","items":{"type":"string","maxLength":3}}
    }})
}
pub(crate) fn version_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "name":{"type":"string","maxLength":120},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
pub(crate) fn item_schema() -> Value {
    json!({"type":"object","required":["company_id","code","name","classification_id","currency","amount","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "name":{"type":"string","maxLength":120},
        "classification_id":{"type":"integer","minimum":1,"description":"From people.payroll.setup.get."},
        "currency":{"type":"string","maxLength":3},
        "amount":{"type":"string","maxLength":40},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
pub(crate) fn employee_rate_schema() -> Value {
    json!({"type":"object","required":["company_id","employee_id","item_id","rate","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "employee_id":{"type":"integer","minimum":1,"description":"A current working employment id in the company."},
        "item_id":{"type":"integer","minimum":1,"description":"The pay item this rate is for."},
        "rate":{"type":"string","maxLength":40,"description":"Exact decimal rate per unit, at most six decimal places."},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
pub(crate) fn period_schema() -> Value {
    json!({"type":"object","required":["company_id","code","starts_on","ends_on","pay_on"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "code":{"type":"string","maxLength":60},
        "starts_on":{"type":"string","format":"date"},
        "ends_on":{"type":"string","format":"date"},
        "pay_on":{"type":"string","format":"date"}
    }})
}
pub(crate) fn mapping_schema() -> Value {
    json!({"type":"object","required":["company_id","source_kind","source_key","item_id","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "source_kind":{"type":"string","maxLength":20},
        "source_key":{"type":"string","maxLength":100},
        "item_id":{"type":"integer","minimum":1,"description":"From people.payroll.setup.get."},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
pub(crate) fn attendance_schema() -> Value {
    json!({"type":"object","required":["company_id","attendance_rule_code","item_id","effective_from"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "attendance_rule_code":{"type":"string","maxLength":40},
        "item_id":{"type":"integer","minimum":1,"description":"From people.payroll.setup.get."},
        "effective_from":{"type":"string","format":"date"},
        "effective_to":{"type":"string","format":"date"}
    }})
}
pub(crate) fn freeze_schema() -> Value {
    json!({"type":"object","required":["company_id","period_id","currency"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "period_id":{"type":"integer","minimum":1,"description":"From people.payroll.setup.get."},
        "currency":{"type":"string","maxLength":3},
        "expected":{"type":"string","maxLength":64}
    }})
}
pub(crate) fn run_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1,"description":"From people.payroll.run.list."}
    }})
}
pub(crate) fn payslip_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id","employee_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1,"description":"From people.payroll.run.list."},
        "employee_id":{"type":"integer","minimum":1}
    }})
}
pub(crate) fn calculate_schema() -> Value {
    let mut schema = run_schema();
    schema["properties"]["epf_choices"] = json!({"type":"array","description":"One answer per employee listed in epf_required by people.payroll.run.get.","items":{"type":"object","required":["employee_id","choice"],"properties":{"employee_id":{"type":"integer","minimum":1},"choice":{"type":"string","enum":["monthly","actual"]}}}});
    schema["properties"]["expected"] = json!({"type":"string","maxLength":64});
    schema
}
pub(crate) fn intake_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id","employee_id","item_id","source_key","evidence","on_date","units","direction"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1,"description":"From people.payroll.run.list."},
        "employee_id":{"type":"integer","minimum":1},
        "item_id":{"type":"integer","minimum":0},
        "source_key":{"type":"string","maxLength":120},
        "evidence":{"type":"string","maxLength":500},
        "on_date":{"type":"string","format":"date"},
        "units":{"type":"string","maxLength":40},
        "direction":{"type":"string","maxLength":20}
    }})
}
pub(crate) fn mapped_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id","employee_id","source_kind","mapping_source","source_key","evidence","on_date","units","direction"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1,"description":"From people.payroll.run.list."},
        "employee_id":{"type":"integer","minimum":1},
        "source_kind":{"type":"string","maxLength":20},
        "mapping_source":{"type":"string","maxLength":100},
        "source_key":{"type":"string","maxLength":120},
        "evidence":{"type":"string","maxLength":500},
        "on_date":{"type":"string","format":"date"},
        "units":{"type":"string","maxLength":40},
        "direction":{"type":"string","maxLength":20}
    }})
}
pub(crate) fn allowance_intake_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id","employee_id","mapping_source","source_key","evidence","on_date","units","direction"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1,"description":"From people.payroll.run.list."},
        "employee_id":{"type":"integer","minimum":1},
        "mapping_source":{"type":"string","maxLength":40},
        "source_key":{"type":"string","maxLength":120},
        "evidence":{"type":"string","maxLength":500},
        "on_date":{"type":"string","format":"date"},
        "units":{"type":"string","maxLength":40},
        "direction":{"type":"string","maxLength":20}
    }})
}

pub(crate) fn time_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id","item_id","employee_ids","basis"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "run_id":{"type":"integer","minimum":1},
        "item_id":{"type":"integer","minimum":1,"description":"A frozen hourly or daily pay item from people.payroll.run.get."},
        "employee_ids":{"type":"array","description":"Choose 1 to 100 different employees.","items":{"type":"integer","minimum":1}},
        "basis":{"type":"string","enum":["clock_hours","clock_days","roster_hours","roster_days"]},
        "alternate_days":{"type":"array","description":"Use the other source on these dates for selected employees. Keep the same hourly or daily rate.","items":{"type":"object","required":["employee_id","date"],"properties":{"employee_id":{"type":"integer","minimum":1},"date":{"type":"string","description":"YYYY-MM-DD"}}}},
        "expected":{"type":"string","maxLength":64}
    }})
}
