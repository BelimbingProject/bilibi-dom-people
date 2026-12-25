//! What the Employees pages show, as AI Connect reads.
use crate::{
    agent::{facade, refusal},
    contacts, WorkspaceError, MANAGE, MODULE, REVIEW, VIEW,
};
use bilibi_affiliation::AffiliationService;
use bilibi_agent_api::{Channels, Handler, Operation, OperationFuture};
use bilibi_database::{Db, Error};
use bilibi_people_workforce::{
    authorization,
    page_read::{self as page, PageCompany, PageRead},
    DirectoryEmployee, WorkforceError, EMPLOYEE_STATUSES, EMPLOYMENT_MANAGE, EMPLOYMENT_VIEW,
};
use bilibi_person::PersonService;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static CORE: OnceLock<(Arc<PersonService>, Arc<AffiliationService>)> = OnceLock::new();

pub(super) fn bind(
    persons: Arc<PersonService>,
    affiliations: Arc<AffiliationService>,
) -> bilibi_module_registry::Result<()> {
    CORE.set((persons, affiliations)).map_err(|_| {
        bilibi_module_registry::RegistryError::Service(
            "duplicate Employee Workspace read binding".into(),
        )
    })
}

static LIST_READ: PageRead = PageRead::new(MODULE, list);
static GET_READ: PageRead = PageRead::new(MODULE, get);
static VIEWS_READ: PageRead = PageRead::new(MODULE, views);

pub(super) const LIST: Operation = Operation {
    key: "people.employee_workspace.employee.list",
    title: "Find employees",
    summary: "Employees in every company the signed-in person can see, with number, status, employment type and supervisor. This is where employee_id comes from for every People operation.",
    keywords: &["employee", "staff", "people", "find", "who", "number", "status", "supervisor", "directory"],
    capability: VIEW,
    input: || page::paged_input(json!({
        "query": page::query("Part of a name, employee number or work email."),
        "status": page::one_of(&EMPLOYEE_STATUSES),
        "employment_type": page::query("Only this employment type code."),
        "supervisor_id": page::id("Only employees who report to this employee."),
    })),
    output: || page::returns_rows("Employees: {employee_id, company_id, company, name, employee_number, work_email, status, employment_type, supervisor_id, supervisor}."),
    handler: Handler::Read(&LIST_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const GET: Operation = Operation {
    key: "people.employee_workspace.employee.get",
    title: "Read an employee",
    summary: "One employee: contacts, employment, work profile, portal access and change requests, with the versions every edit needs.",
    keywords: &["employee", "staff", "profile", "employment", "version", "access", "change request"],
    capability: VIEW,
    input: || {
        let mut schema = page::input(json!({
            "employee_id": page::id("From people.employee_workspace.employee.list."),
        }));
        schema["required"] = json!(["employee_id"]);
        schema
    },
    output: || page::returns("company_id, employee (as in the list), contacts {personal_email, personal_phone, designation, work_email, work_phone} with restricted naming those withheld, employment {version, employee_number, employment_type, status, employment_start, employment_end, supervisor_employment_id, department_id, person_id, affiliation_id} or null without permission, work_profile {version, work_location, work_arrangement, notes}, portal_access {version, portal_enabled, reason}, change_requests [{id, field, proposed_value, reason, status, inserted_at, next}] and next. Each update takes the version of its own part. employment_types and departments list the choices when they can be changed."),
    handler: Handler::Read(&GET_READ),
    channels: Channels::Every,
    step_up: &[],
};
pub(super) const VIEWS: Operation = Operation {
    key: "people.employee_workspace.view.list",
    title: "My saved employee views",
    summary: "The employee-list searches the signed-in person has saved.",
    keywords: &["employee", "view", "saved", "search"],
    capability: VIEW,
    input: || page::input(json!({})),
    output: || page::returns("company_id and views [{id, name, search, status}]."),
    handler: Handler::Read(&VIEWS_READ),
    channels: Channels::Every,
    step_up: &[],
};

fn supervisor(row: &DirectoryEmployee) -> Option<i64> {
    row.employee
        .supervisor_reference
        .as_ref()
        .and_then(|supervisor| supervisor.stable_id.parse().ok())
}
fn employee_rows(employees: &[DirectoryEmployee]) -> Vec<Value> {
    let names: BTreeMap<_, _> = employees
        .iter()
        .map(|row| (row.id, row.employee.display_name.as_str()))
        .collect();
    employees
        .iter()
        .map(|row| {
            let supervisor = supervisor(row);
            json!({
                "employee_id": row.id,
                "name": row.employee.display_name,
                "employee_number": row.employee.employee_number,
                "work_email": row.employee.email,
                "status": row.status,
                "employment_type": row.employment_type,
                "supervisor_id": supervisor,
                "supervisor": supervisor.and_then(|id| names.get(&id)),
            })
        })
        .collect()
}

fn list<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let mut all = Vec::new();
        for company in page::companies(db, scope, input, VIEW).await? {
            let employees = facade()?
                .employees(db, scope, company.id)
                .await
                .map_err(refusal)?;
            let mut rows = employee_rows(&employees);
            page::of_company(&mut rows, &company);
            all.extend(rows);
        }
        page::keep(
            &mut all,
            input,
            &["status", "employment_type", "supervisor_id"],
        );
        page::search(&mut all, input, &["name", "employee_number", "work_email"]);
        Ok(page::paged(all, input))
    })
}

fn get<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let workspace = facade()?;
        let id = input["employee_id"].as_i64().ok_or(Error::Invalid)?;
        let mut found = None;
        for company in page::companies(db, scope, input, VIEW).await? {
            match workspace.employee(db, scope, company.id, id).await {
                Ok(employee) => {
                    found = Some((company, employee));
                    break;
                }
                Err(WorkspaceError::Workforce(WorkforceError::NotFound)) => {}
                Err(error) => return Err(refusal(error)),
            }
        }
        let (company, employee) = found.ok_or(bilibi_agent_api::Error::NotFound)?;
        // The supervisor is read beside the employee only for their name.
        let mut read = vec![employee.clone()];
        if let Some(supervisor) = supervisor(&employee) {
            read.push(
                workspace
                    .employee(db, scope, company.id, supervisor)
                    .await
                    .map_err(refusal)?,
            );
        }
        let mut row = employee_rows(&read);
        row.truncate(1);
        page::of_company(&mut row, &company);

        let client = db.get().await.map_err(Error::from)?;
        let can = |capability| authorization::allowed(&**client, scope, company.id, capability);
        let employment = if can(EMPLOYMENT_VIEW).await {
            match workspace
                .workforce
                .employment(&**client, scope, company.id, id)
                .await
            {
                Ok(read) => Some(
                    read.require_current()
                        .map_err(|_| refusal(WorkforceError::Unavailable.into()))?,
                ),
                Err(WorkforceError::Unauthorized) => None,
                Err(error) => return Err(refusal(error.into())),
            }
        } else {
            None
        };
        let employs = employment.is_some() && can(EMPLOYMENT_MANAGE).await;
        let types: Vec<_> = if employs {
            workspace
                .workforce
                .employment_types(&**client, scope, company.id)
                .await
                .map_err(|error| refusal(error.into()))?
                .iter()
                .map(|kind| json!({"code": kind.code, "label": kind.label}))
                .collect()
        } else {
            vec![]
        };
        let departments: Vec<_> = if employs && can("admin.company.view").await {
            match bilibi_company::list_departments(
                &**client,
                scope,
                company.id,
                bilibi_company::DepartmentSort::Name,
                bilibi_company::SortDirection::Asc,
            )
            .await
            {
                Ok(rows) => rows
                    .into_iter()
                    .map(|row| json!({"id": row.id, "name": row.type_name}))
                    .collect(),
                Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => vec![],
                Err(error) => return Err(error.into()),
            }
        } else {
            vec![]
        };
        let (persons, affiliations) = CORE.get().ok_or(Error::Internal)?;
        let mut shown = json!({});
        let mut restricted = vec![];
        for contact in contacts::read(
            persons,
            affiliations,
            db,
            scope,
            &employee,
            employment.as_ref(),
        )
        .await?
        {
            let key = match contact.key {
                "email" => "personal_email",
                "phone" => "personal_phone",
                "title" => "designation",
                other => other,
            };
            if contact.shown {
                shown[key] = json!(contact.value);
            } else {
                restricted.push(key);
            }
        }
        shown["restricted"] = json!(restricted);
        let facts = async {
            Ok::<_, WorkspaceError>((
                workspace
                    .work_profile_record(db, scope, company.id, id)
                    .await?,
                workspace.access_record(db, scope, company.id, id).await?,
                workspace.change_requests(db, scope, company.id, id).await?,
            ))
        };
        let (profile, access, requests) = facts.await.map_err(refusal)?;
        let mut work_profile = json!(profile.value);
        work_profile["version"] = json!(profile.version);
        let mut portal_access = json!(access.value);
        portal_access["version"] = json!(access.version);
        let reviews = can(REVIEW).await;
        let mut change_requests = page::rows(&requests);
        for request in &mut change_requests {
            request["next"] = if reviews && request["status"] == "pending" {
                json!(["people.employee_workspace.change.review"])
            } else {
                json!([])
            };
        }
        page::without(
            &mut change_requests,
            &["requested_by_actor_id", "reviewed_by_actor_id"],
        );
        let mut employment = page::rows(employment.as_slice());
        page::without(&mut employment, &["id", "platform_company_id", "metadata"]);
        let mut next = vec![];
        if employs {
            next.push("people.workforce.employment.update");
        }
        if can(MANAGE).await {
            next.extend([
                "people.employee_workspace.profile.update",
                "people.employee_workspace.access.update",
                "people.employee_workspace.change.request",
            ]);
        }
        Ok(json!({
            "company_id": company.id,
            "company": company.name,
            "employee": row.remove(0),
            "contacts": shown,
            "employment": employment.pop(),
            "employment_types": types,
            "departments": departments,
            "work_profile": work_profile,
            "portal_access": portal_access,
            "change_requests": change_requests,
            "next": next,
        })
        .into())
    })
}

fn views<'a>(db: &'a mut Db, scope: &'a Scope, input: &'a Value) -> OperationFuture<'a> {
    Box::pin(async move {
        let company = PageCompany::of(db, scope, input, VIEW).await?;
        let views = facade()?
            .saved_views(db, scope, company.id())
            .await
            .map_err(refusal)?;
        Ok(company.head(json!({"views": views})))
    })
}
