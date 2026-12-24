//! The calendar on the People references page, as an AI Connect read.
use crate::{
    agent::{facade, refusal},
    MODULE, VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

static EXCEPTIONS_READ: PageRead = PageRead::new(MODULE, exceptions);

pub(super) const EXCEPTIONS: Operation = Operation {
    key: "people.reference_data.exception.list",
    title: "List calendar exceptions",
    summary: "The days a company's calendar treats specially, such as public holidays.",
    keywords: &[
        "reference",
        "people",
        "calendar",
        "exception",
        "holiday",
        "public holiday",
    ],
    capability: VIEW,
    input: || {
        page::paged_input(json!({
            "from": page::date("Only days on or after this one."),
            "to": page::date("Only days on or before this one."),
            "query": page::query("Part of a label."),
        }))
    },
    output: || page::returns_rows("Days: {id, company_id, company, on_date, label}."),
    handler: Handler::Read(&EXCEPTIONS_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn exceptions<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let mut rows: Vec<_> = facade()?
            .list_calendar_exceptions(db, scope, company.id())
            .await
            .map_err(refusal)?
            .iter()
            .map(
                |day| json!({"id": day.id, "on_date": day.on_date.to_string(), "label": day.label}),
            )
            .collect();
        page::of_company(&mut rows, &company.company);
        page::during(&mut rows, input, "on_date", "on_date");
        page::search(&mut rows, input, &["label"]);
        Ok(page::paged(rows, input))
    })
}
