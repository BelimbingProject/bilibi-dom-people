//! PE2 running-system proof: actual facades and the mounted live page over the
//! disposable database, including stale browser intents and revoked grants.
use super::*;
use bilibi_people_employee_workspace::{EmployeeWorkspace, WorkspaceError, MANAGE, REVIEW, VIEW};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

fn prove(value: bool, step: &str) -> Result<()> {
    if !value {
        eprintln!("PE2 failed: {step}");
        return Err(Error::Internal);
    }
    println!("PE2: {step}");
    Ok(())
}
fn saved<T>(result: std::result::Result<T, WorkspaceError>) -> Result<T> {
    result.map_err(|e| {
        eprintln!("PE2 unexpected refusal: {e}");
        Error::Internal
    })
}

pub(super) async fn run(
    pool: &bilibi_database_pool::Pool,
    db: &mut bilibi_database::Db,
    services: &Services,
    client: &tokio_postgres::Client,
    admin: &Scope,
    manager: &Scope,
    viewer: &Scope,
    employee: i64,
) -> Result<()> {
    let workspace = services.get::<EmployeeWorkspace>(bilibi_people_employee_workspace::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        VIEW,
        MANAGE,
        REVIEW,
        EMPLOYMENT_VIEW,
        EMPLOYMENT_MANAGE,
        "admin.person.view",
        "admin.affiliation.view",
        "admin.audit.log.list",
    ] {
        grants
            .set_direct(
                db,
                admin,
                MANAGER,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    // Two first edits to an absent profile must not both claim version zero.
    let mut absent = None;
    for row in saved(workspace.employees(db, manager, COMPANY).await)? {
        if saved(
            workspace
                .work_profile_record(db, manager, COMPANY, row.id)
                .await,
        )?
        .id
        .is_none()
        {
            absent = Some(row.id);
            break;
        }
    }
    let absent = absent.ok_or(Error::Internal)?;
    let first_request = {
        let workspace = workspace.clone();
        let manager = manager.clone();
        let text = "First concurrent edit";
        move |mut unit| async move {
            workspace
                .update_work_profile(&mut unit, &manager, COMPANY, absent, 0, "notes", text)
                .await
        }
    };
    let second_request = {
        let workspace = workspace.clone();
        let manager = manager.clone();
        let text = "Second concurrent edit";
        move |mut unit| async move {
            workspace
                .update_work_profile(&mut unit, &manager, COMPANY, absent, 0, "notes", text)
                .await
        }
    };
    let (a, b) = bilibi_walkthrough_fixture::race(pool, first_request, second_request).await?;
    prove(
        matches!(
            (&a, &b),
            (Ok(_), Err(WorkspaceError::Stale)) | (Err(WorkspaceError::Stale), Ok(_))
        ),
        "concurrent first edits serialize and only one version-zero write succeeds",
    )?;
    let old = saved(
        workspace
            .work_profile_record(db, manager, COMPANY, employee)
            .await,
    )?;
    saved(
        workspace
            .update_work_profile(
                db,
                manager,
                COMPANY,
                employee,
                old.version,
                "work_location",
                "Detail proof location",
            )
            .await,
    )?;
    prove(
        matches!(
            workspace
                .update_work_profile(
                    db,
                    manager,
                    COMPANY,
                    employee,
                    old.version,
                    "notes",
                    "stale edit"
                )
                .await,
            Err(WorkspaceError::Stale)
        ),
        "a stale profile version refuses without overwriting",
    )?;
    let current = saved(
        workspace
            .work_profile_record(db, manager, COMPANY, employee)
            .await,
    )?;
    prove(
        current.version == old.version + 1
            && current.value.work_location.as_deref() == Some("Detail proof location"),
        "profile changes advance the stored version",
    )?;
    saved(
        workspace
            .update_work_profile(
                db,
                manager,
                COMPANY,
                employee,
                current.version,
                "notes",
                "Detail proof note",
            )
            .await,
    )?;
    let profile = saved(
        workspace
            .work_profile_record(db, manager, COMPANY, employee)
            .await,
    )?;
    prove(
        profile.value.work_location == current.value.work_location,
        "changing one profile field preserves the other facts",
    )?;
    prove(
        matches!(
            workspace
                .update_work_profile(
                    db,
                    manager,
                    COMPANY,
                    employee,
                    profile.version,
                    "work_location",
                    &"x".repeat(201)
                )
                .await,
            Err(WorkspaceError::Workforce(WorkforceError::Invalid(_)))
        ),
        "profile validation refuses oversized inline values",
    )?;
    let old_access = saved(
        workspace
            .access_record(db, manager, COMPANY, employee)
            .await,
    )?;
    saved(
        workspace
            .update_access(
                db,
                manager,
                COMPANY,
                employee,
                old_access.version,
                "portal_enabled",
                "true",
            )
            .await,
    )?;
    prove(
        matches!(
            workspace
                .update_access(
                    db,
                    manager,
                    COMPANY,
                    employee,
                    old_access.version,
                    "reason",
                    "stale eligibility edit"
                )
                .await,
            Err(WorkspaceError::Stale)
        ),
        "portal eligibility has an independent version fence",
    )?;
    let access = saved(
        workspace
            .access_record(db, manager, COMPANY, employee)
            .await,
    )?;
    saved(
        workspace
            .update_access(
                db,
                manager,
                COMPANY,
                employee,
                access.version,
                "reason",
                "Detail proof eligibility",
            )
            .await,
    )?;
    prove(
        saved(workspace.access(db, manager, COMPANY, employee).await)?
            .is_some_and(|a| a.portal_enabled),
        "editing an access reason preserves eligibility",
    )?;
    prove(
        matches!(
            workspace
                .update_work_profile(
                    db,
                    viewer,
                    COMPANY,
                    employee,
                    profile.version,
                    "notes",
                    "denied"
                )
                .await,
            Err(WorkspaceError::Workforce(WorkforceError::Unauthorized))
        ),
        "a reader cannot invoke inline write facades",
    )?;

    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(db, "manager@example.test", "bilibi-dev")
        .await
        .map_err(|error| {
            eprintln!("PE2 sign-in: {error}");
            Error::Internal
        })?;
    let session = {
        let connection = db.get().await?;
        users.sessions.check(&**connection, &login.token).await?
    };
    let page = services.get::<PageService<Scope, Error>>("people/employee_workspace.pages")?;
    let path = HashMap::from([("id".into(), employee.to_string())]);
    let query = HashMap::from([("company_id".into(), COMPANY.to_string())]);
    let mut state = page
        .0
        .mount(PageRequest {
            db,
            operation: "employee",
            scope: Some(&session),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    prove(
        body.html.contains("employee-employment-facts")
            && body.html.contains("work-profile-facts")
            && body.html.contains("portal-access-facts"),
        "mounted detail renders employment, work profile and portal access",
    )?;
    prove(
        body.html
            .contains(&format!("data-record-id=\"{employee}\"")),
        "workspace follow announces the employee id rather than the page id",
    )?;
    prove(
        state.panels().len() == 3,
        "all three fact sections use shared audit history",
    )?;

    // Core contact restrictions must render as restricted, not as an empty
    // contact or as a fallback to an earlier directory value.
    let restrictions = services
        .get::<bilibi_authz::restrictions::FieldRestrictions>("base/authz.field_restrictions")?;
    let previous = restrictions
        .list(db, admin)
        .await?
        .into_iter()
        .find(|r| r.table_id == "person_affiliations" && r.field_id == "work_email")
        .map(|r| r.role_ids);
    let owner_role = tenant_owner_role(client, admin).await?;
    restrictions
        .put(
            db,
            admin,
            "person_affiliations",
            "work_email",
            &[owner_role],
        )
        .await?;
    let masked = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    prove(
        masked.html.contains("employee-work_email-restricted"),
        "Core's work-email mask renders the restricted marker in the detail page",
    )?;
    if let Some(roles) = previous {
        restrictions
            .put(db, admin, "person_affiliations", "work_email", &roles)
            .await?;
    } else {
        restrictions
            .remove(db, admin, "person_affiliations", "work_email")
            .await?;
    }

    let commit = json!({"type":"save_field","id":employee.to_string(),"field":"notes","value":"not saved","version":old.version.to_string()});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&commit),
        })
        .await?;
    prove(
        body.html.contains("data-status=\"error\"")
            && body
                .html
                .contains("Someone else changed this. Reload and try again."),
        "a stale live commit renders a recoverable field refusal",
    )?;

    prove(
        body.html.contains("people-employee-requests")
            && body.html.contains("data-unframed")
            && body.html.contains("open-employee-request")
            && !body.html.contains("employee-change-request-dialog")
            && !body.html.contains("id=\"employee-change-request\""),
        "change requests table is unframed and its form opens from the section heading modal",
    )?;
    let open_request = json!({"type":"open_request_change"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&open_request),
        })
        .await?;
    prove(
        body.html.contains("id=\"employee-change-request-dialog\"")
            && body.html.contains("id=\"employee-change-request\""),
        "open_request_change renders the change-request modal",
    )?;
    let invalid = json!({"type":"request_change","request[field]":"full_name","request[proposed_value]":"","request[reason]":"Keep this draft"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&invalid),
        })
        .await?;
    prove(
        body.html.contains("id=\"employee-change-request-dialog\"")
            && body.html.contains("employee-request-errors")
            && body.html.contains("Keep this draft"),
        "invalid change request keeps the modal open with errors and draft input",
    )?;
    let cancel_request = json!({"type":"cancel_request_change"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&cancel_request),
        })
        .await?;
    prove(
        !body.html.contains("id=\"employee-change-request-dialog\""),
        "cancel_request_change closes the change-request modal",
    )?;
    state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&open_request),
        })
        .await?;
    let submit = json!({"type":"request_change","request[field]":"full_name","request[proposed_value]":"PE2 approved proposal","request[reason]":"Detail proof"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&submit),
        })
        .await?;
    prove(
        !body.html.contains("id=\"employee-change-request-dialog\""),
        "valid change request closes the modal after recording",
    )?;
    let request = saved(
        workspace
            .change_requests(db, manager, COMPANY, employee)
            .await,
    )?
    .into_iter()
    .find(|r| r.proposed_value == "PE2 approved proposal")
    .ok_or(Error::Internal)?;
    let open = json!({"type":"approve_change","value":request.id.to_string()});
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&open),
        })
        .await?;
    prove(
        body.html.contains("Approve profile change request?")
            && saved(
                workspace
                    .change_requests(db, manager, COMPANY, employee)
                    .await,
            )?
            .iter()
            .any(|r| r.id == request.id && r.status == "pending"),
        "review selection opens confirmation without writing",
    )?;
    let cancel = json!({"type":"cancel_review"});
    state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&cancel),
        })
        .await?;
    let confirm = json!({"type":"confirm_review","id":"999999","decision":"rejected"});
    state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&confirm),
        })
        .await?;
    prove(
        saved(
            workspace
                .change_requests(db, manager, COMPANY, employee)
                .await,
        )?
        .iter()
        .any(|r| r.id == request.id && r.status == "pending"),
        "confirming after cancel cannot review a posted id",
    )?;
    state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&open),
        })
        .await?;
    state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&confirm),
        })
        .await?;
    prove(
        saved(
            workspace
                .change_requests(db, manager, COMPANY, employee)
                .await,
        )?
        .iter()
        .any(|r| r.id == request.id && r.status == "approved"),
        "confirmation uses the server-held id and decision",
    )?;
    let again = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&open),
        })
        .await?;
    prove(
        again.html.contains("Request cannot be reviewed."),
        "a reviewed request cannot be selected again",
    )?;

    let access = saved(
        workspace
            .access_record(db, manager, COMPANY, employee)
            .await,
    )?;
    let commit = json!({"type":"save_field","id":employee.to_string(),"field":"reason","value":"forbidden","version":access.version.to_string()});
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            MANAGE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Event(&commit),
        })
        .await?;
    prove(
        body.html.contains("You do not have permission")
            && body.html.contains("data-editable=\"false\""),
        "revoking manage mid-page refuses the next edit and renders facts read-only",
    )?;
    prove(
        saved(
            workspace
                .access_record(db, manager, COMPANY, employee)
                .await,
        )?
        .version
            == access.version,
        "a forbidden live commit makes no write",
    )?;
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            MANAGE,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let body = state
        .update(LiveRequest {
            db,
            scope: &session,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    prove(
        body.html.contains("This employee is unavailable")
            && !body.html.contains("Detail proof location")
            && state.panels().is_empty(),
        "revoking view clears facts and history from the mounted state",
    )?;
    grants
        .set_direct(
            db,
            admin,
            MANAGER,
            VIEW,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    let audit: i64 = client.query_one("SELECT count(*) FROM base_audit_mutations WHERE tenant_id=$1 AND auditable_type IN ('people_employee_workspace_profile','people_employee_access','people_employee_change_request')", &[&manager.tenant()]).await?.get(0);
    prove(
        audit >= 6,
        "inline fact and review changes produce audit mutations",
    )?;
    println!("PE2 browser record: /people/employees/{employee}?company_id={COMPANY}");
    Ok(())
}

walkthrough_step!("employee_detail", after = ["training"], |ctx| async move {
    let client = bilibi_walkthrough_fixture::checking().await?;
    // PE2: independent detail-page proof block, defined at the end.
    crate::employee_detail::run(
        &ctx.pool,
        &mut ctx.db,
        &ctx.services,
        &client,
        &ctx.admin,
        &ctx.manager,
        &ctx.viewer,
        ctx.staff_employment.id,
    )
    .await?;

    Ok(())
});
