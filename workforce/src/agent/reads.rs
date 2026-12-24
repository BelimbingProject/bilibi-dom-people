//! Working employee statuses and headcount, as an AI Connect read.
use super::{facade, refusal};
use crate::{
    page_read::{self as page, PageCompany, PageRead},
    WorkforceError, MODULE, SETTINGS_MANAGE,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

static SETTINGS_READ: PageRead = PageRead::opened_by(
    MODULE,
    "people.workforce.working_statuses.replace",
    settings,
);

pub(super) const SETTINGS: Operation = Operation {
    key: "people.workforce.settings.get",
    title: "Working statuses and headcount",
    summary: "The employment statuses a company counts as working staff, and how many employees have each status.",
    keywords: &["workforce", "working", "status", "headcount", "employees", "settings"],
    capability: SETTINGS_MANAGE,
    input: || page::input(json!({})),
    output: || page::returns("company_id, working_statuses, and headcount {total, working, by_status [{status, count}]}, which is null without permission to view employments."),
    handler: Handler::Read(&SETTINGS_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn settings<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let workforce = facade()?;
        let company = PageCompany::of(db, scope, input, SETTINGS_MANAGE).await?;
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        let statuses = workforce
            .working_statuses(&**client, scope, company.id())
            .await
            .map_err(refusal)?
            .value;
        let headcount = match workforce
            .employment_summary(&**client, scope, company.id())
            .await
        {
            Ok(read) => read.value,
            Err(WorkforceError::Unauthorized) => None,
            Err(error) => return Err(refusal(error)),
        };
        Ok(company.head(json!({
            "working_statuses": statuses,
            "headcount": headcount,
        })))
    })
}
