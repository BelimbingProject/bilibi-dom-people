//! What the Progression pages show, as AI Connect reads.
use crate::{
    agent::{facade, refusal},
    PageOptions, ProgressionError, MODULE, POLICY_MANAGE, POLICY_VIEW, SELF_VIEW,
};
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::Db;
use bilibi_people_workforce::page_read::{self as page, PageCompany, PageRead};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const STAMPS: [&str; 2] = ["actor_user_id", "published_by_user_id"];

static MY_READ: PageRead = PageRead::new(MODULE, my);
static POLICIES_READ: PageRead = PageRead::new(MODULE, policies);

pub(super) const MY: Operation = Operation {
    key: "people.progression.my.get",
    title: "My progression: which criteria I meet",
    summary: "How the signed-in person stands against each published progression policy, criterion by criterion.",
    keywords: &["progression", "my", "promotion", "criteria", "policy", "level", "career"],
    capability: SELF_VIEW,
    input: || page::input(json!({})),
    output: || page::returns("company_id, employee_id and explanations [{policy {id, code, version, name, effective_from, rules}, status (met, not_met or unknown), rules [{source, code, status, required_level, observed_level, ...}]}], empty while no policy is published."),
    handler: Handler::Read(&MY_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const POLICIES: Operation = Operation {
    key: "people.progression.policy.list",
    title: "Progression policies",
    summary: "A company's progression policies in every version, with their skill and performance criteria.",
    keywords: &["progression", "policy", "criteria", "promotion", "draft"],
    capability: POLICY_VIEW,
    input: || page::paged_input(json!({
        "status": page::one_of(&["draft", "published"]),
        "query": page::query("Part of a policy's code or name."),
    })),
    output: || page::returns_rows("Policies: {id, company_id, company, code, version, name, effective_from, rules, status, published_at, next}. id is the policy_id of people.progression.policy.publish."),
    handler: Handler::Read(&POLICIES_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn my<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let progression = facade()?;
        let company = progression
            .workforce
            .own_company(db, scope, input, SELF_VIEW)
            .await?;
        let standing = match progression.explain(db, scope, company.id()).await {
            Ok(standing) => standing,
            // The page says so too; it is no reason to refuse the question.
            Err(ProgressionError::NoPublishedPolicy) => {
                return Ok(company.head(json!({"employee_id": null, "explanations": []})))
            }
            Err(error) => return Err(refusal(error)),
        };
        let mut explanations = page::rows(&standing.explanations);
        for explanation in &mut explanations {
            page::without(std::slice::from_mut(&mut explanation["policy"]), &STAMPS);
        }
        Ok(company.head(json!({
            "employee_id": standing.employee_id,
            "explanations": explanations,
        })))
    })
}

fn policies<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let progression = facade()?;
        let company = PageCompany::of(db, scope, input, POLICY_VIEW).await?;
        let id = company.id();
        let read = async {
            let mut found = Vec::new();
            for number in 1.. {
                let options = PageOptions {
                    page: number,
                    page_size: 100,
                };
                let page = progression.policies(db, scope, id, options).await?;
                let last = number * page.page_size >= page.total;
                found.extend(page.rows);
                if last {
                    break;
                }
            }
            Ok::<_, ProgressionError>(found)
        };
        let found = read.await.map_err(refusal)?;
        let manages = progression.allowed(db, scope, id, POLICY_MANAGE).await;
        let mut rows = page::rows(&found);
        for row in &mut rows {
            row["next"] = if manages && row["status"] == "draft" {
                json!(["people.progression.policy.publish"])
            } else {
                json!([])
            };
        }
        page::without(&mut rows, &STAMPS);
        page::of_company(&mut rows, &company.company);
        page::keep(&mut rows, input, &["status"]);
        page::search(&mut rows, input, &["code", "name"]);
        Ok(page::paged(rows, input))
    })
}
