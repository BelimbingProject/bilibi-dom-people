//! What the Organisation page shows, as an AI Connect read.
use crate::{
    agent::{facade, refusal},
    PositionProjection, MANAGE, MAX_PAGE_SIZE, MODULE, VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::collections::BTreeMap;

static POSITIONS_READ: PageRead = PageRead::new(MODULE, positions);

pub(super) const POSITIONS: Operation = Operation {
    key: "people.organisation.position.list",
    title: "Positions, holders and vacancies",
    summary: "A company's positions on one day: title, the position each reports to, who holds it and whether it is vacant.",
    keywords: &["organisation", "position", "vacant", "vacancy", "holder", "reporting", "tree", "job", "chart"],
    capability: VIEW,
    input: || page::paged_input(json!({
        "as_of": page::date("Today when left out."),
        "position_id": page::id("Only this position."),
        "parent_id": page::id("Only positions that report to this one."),
        "vacant": {"type": "boolean", "description": "Only vacant positions, or only filled ones."},
        "query": page::query("Part of a position's title or code."),
    })),
    output: || page::returns_rows("Positions: {position_id, company_id, company, code, title, version, parent_id, parent, vacant, holders: [{assignment_id, employee_id, employee, kind}], holders_incomplete}. title and version are the ones in force that day; both are null when none is. employee is the name, given to people who may see employees."),
    handler: Handler::Read(&POSITIONS_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn number(id: &str) -> Option<i64> {
    id.parse().ok()
}

fn organisation_of(
    company: i64,
) -> bilibi_database::Result<Option<bilibi_party_ids::OrganisationId>> {
    bilibi_party_ids::OrganisationId::new(company)
        .map(Some)
        .map_err(|_| bilibi_database::Error::Invalid)
}

fn positions<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let organisation = facade()?;
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let id = company.id();
        let as_of: Date = match input["as_of"].as_str() {
            Some(day) => day
                .parse()
                .map_err(|_| bilibi_agent_api::invalid("as_of", "Enter a valid date."))?,
            None => {
                let client = db.get().await.map_err(bilibi_database::Error::from)?;
                bilibi_datetime::company_today(&**client, scope, organisation_of(id)?).await?
            }
        };
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        // Every page: a parent's title and a filter both reach past one page.
        let mut found: Vec<PositionProjection> = Vec::new();
        for page in 1.. {
            let rows = organisation
                .positions(&**client, scope, id, as_of, page, MAX_PAGE_SIZE)
                .await
                .map_err(refusal)?;
            let last = (rows.len() as i64) < MAX_PAGE_SIZE;
            found.extend(rows);
            if last {
                break;
            }
        }
        // The page names holders only in its assignment picker; a person who
        // sees neither that nor the employee list gets the id alone.
        let mut names = BTreeMap::new();
        if authorization::allowed(&**client, scope, id, MANAGE).await
            || authorization::allowed(
                &**client,
                scope,
                id,
                bilibi_people_workforce::EMPLOYEE_WORKSPACE_VIEW,
            )
            .await
        {
            names = organisation
                .workforce
                .employee_labels(&**client, scope, id)
                .await
                .map_err(|error| refusal(error.into()))?;
        }
        let titles: BTreeMap<_, _> = found
            .iter()
            .filter_map(|position| {
                let title = position.title.as_ref().unwrap_or(&position.code);
                Some((number(&position.reference.stable_id)?, title.clone()))
            })
            .collect();
        let mut rows: Vec<Value> = found
            .iter()
            .map(|position| {
                let parent = position
                    .parent_reference
                    .as_ref()
                    .and_then(|parent| number(&parent.stable_id));
                let holders: Vec<_> = position
                    .assignments
                    .iter()
                    .map(|held| {
                        let employee = number(&held.employee_reference.stable_id);
                        json!({
                            "assignment_id": number(&held.reference.stable_id),
                            "employee_id": employee,
                            "employee": employee.and_then(|id| names.get(&id)),
                            "kind": held.kind,
                        })
                    })
                    .collect();
                json!({
                    "position_id": number(&position.reference.stable_id),
                    "code": position.code,
                    "title": position.title,
                    "version": position.version,
                    "parent_id": parent,
                    "parent": parent.and_then(|id| titles.get(&id)),
                    "vacant": position.vacant,
                    "holders": holders,
                    "holders_incomplete": position.assignments_incomplete,
                })
            })
            .collect();
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["position_id", "parent_id", "vacant"]);
        page::search(&mut rows, input, &["title", "code"]);
        Ok(page::paged(rows, input))
    })
}
