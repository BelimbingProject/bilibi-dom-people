//! Who sees the History of every People page, on a database another People
//! walkthrough has filled. No account but the auditor holds the audit
//! permission. Each line is `ok` or `FAIL`; the run fails if any check does.
//!
//! Accounts and grants are plain SQL, as an administrator would set them on
//! the Users and Roles pages. Run it only on a disposable database.
use bilibi_agent_api::Registry;
use bilibi_authz::{
    grants::Grants,
    history::{self, PageHistory, Reader, Trail},
};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Access, Method, Route, ROUTES},
    Catalog,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const AUDIT: &str = "admin.audit.log.list";
const COMPANY_WIDE: &str = "people.workforce.company-wide.manage";
/// Tenant 2's manager and the company they work in.
const OTHER_TENANT: i64 = 2;

fn fail(error: impl std::fmt::Display) -> Error {
    eprintln!("page history: {error}");
    Error::Internal
}

#[derive(Default)]
struct Proof {
    failed: Vec<String>,
}
impl Proof {
    fn check(&mut self, label: &str, ok: bool) {
        println!("{} {label}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failed.push(label.into());
        }
    }
}

struct Account<'a> {
    app: &'a bilibi_web::App,
    token: String,
    scope: Scope,
}
impl<'a> Account<'a> {
    async fn sign_in(app: &'a bilibi_web::App, db: &mut Db, email: &str) -> Result<Self> {
        let login = app
            .user
            .login(db, email, bilibi_walkthrough_fixture::PASSWORD)
            .await
            .map_err(fail)?;
        let scope = app.security.guard(db, &login.token).await.map_err(fail)?;
        Ok(Self {
            app,
            token: login.token,
            scope,
        })
    }

    /// What the page's declaration answers this account.
    async fn trail(&self, db: &Db, page: &Page) -> Result<Option<Trail>> {
        let client = db.get().await?;
        let auditor = bilibi_authz::authorize_key(&**client, &self.scope, AUDIT)
            .await
            .is_ok();
        let address: BTreeMap<String, String> = page
            .address
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        page.declared
            .trail(
                db,
                &self.scope,
                &address,
                if auditor {
                    Reader::Auditor
                } else {
                    Reader::Editor
                },
            )
            .await
    }

    /// The panel the host mounts on the page, or `None` when it is refused.
    async fn panel(&self, db: &mut Db, page: &Page) -> Result<Option<String>> {
        let service = self
            .app
            .services
            .get::<PageService<Scope, Error>>("base/audit_views.history")?;
        let path = HashMap::from([
            ("panel".to_owned(), "page-history".to_owned()),
            ("service".to_owned(), page.declared.service.to_owned()),
            ("operation".to_owned(), page.operation.to_owned()),
            ("address".to_owned(), json!(page.address).to_string()),
        ]);
        self.draw(db, &service, "page", &path).await
    }

    /// Whether the page's route admits this account.
    async fn opens(&self, db: &Db, page: &Page) -> Result<bool> {
        let keys = match page.access {
            Access::Capability(key) => vec![*key],
            Access::AnyOf(keys) => keys.to_vec(),
            Access::SignedIn => return Ok(true),
            _ => return Ok(false),
        };
        bilibi_authz::history::holds_any(db, &self.scope, &keys).await
    }

    async fn draw(
        &self,
        db: &mut Db,
        service: &PageService<Scope, Error>,
        operation: &'static str,
        path: &HashMap<String, String>,
    ) -> Result<Option<String>> {
        let refused = |error| match error {
            Error::Forbidden | Error::NotFound | Error::Invalid => Ok(None),
            error => Err(error),
        };
        let mounted = service
            .0
            .mount(PageRequest {
                db,
                operation,
                scope: Some(&self.scope),
                path,
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await;
        let mut state = match mounted {
            Ok(state) => state.ok_or(Error::Internal)?,
            Err(error) => return refused(error),
        };
        match state
            .update(LiveRequest {
                db,
                scope: &self.scope,
                credential: &self.token,
                input: LiveInput::Refresh,
            })
            .await
        {
            Ok(body) => Ok(Some(body.html)),
            Err(error) => refused(error),
        }
    }

    /// What an AI connection of this account reads for the page.
    async fn ai(&self, db: &mut Db, page: &Page) -> Result<Option<String>> {
        let registry = self
            .app
            .services
            .get::<Registry>("base/agent_api.registry")?;
        let mut path = page.route.to_owned();
        let mut query = Vec::new();
        for (name, value) in &page.address {
            let part = format!("{{{name}}}");
            if path.contains(&part) {
                path = path.replace(&part, value);
            } else {
                query.push(format!("{name}={value}"));
            }
        }
        if !query.is_empty() {
            path = format!("{path}?{}", query.join("&"));
        }
        Ok(registry
            .read(
                db,
                &self.scope,
                "base.audit_views.record.history",
                &json!({"page": path}),
            )
            .await
            .ok()
            .map(|answer| answer["result"].to_string()))
    }
}

/// One declared page at one address.
struct Page {
    declared: &'static PageHistory,
    operation: &'static str,
    route: &'static str,
    access: &'static Access,
    address: HashMap<String, String>,
}
impl Page {
    fn name(&self) -> String {
        format!("{} ({})", self.route, self.operation)
    }
    /// The page works in the reader's current company: no address names one.
    fn at_the_desk(&self) -> bool {
        !self.address.contains_key("company_id")
    }
    fn at(&self, name: &str, value: &str) -> Self {
        let mut address = self.address.clone();
        address.insert(name.into(), value.into());
        Self { address, ..*self }
    }
}

/// The records behind a trail, comparable between two readers.
fn records(trail: &Trail) -> BTreeSet<String> {
    trail
        .sets
        .iter()
        .map(|set| format!("{} {:?} {}", set.kind, set.id, json!(set.filter)))
        .collect()
}
fn ids(trail: &Trail, kind: &str) -> Vec<i64> {
    trail
        .sets
        .iter()
        .filter(|set| set.kind == kind)
        .filter_map(|set| set.id.as_ref()?.parse().ok())
        .collect()
}

/// The newest record of a page that opens one, or `None` without records.
fn record_address(operation: &str, route: &str) -> Option<&'static str> {
    Some(match (operation, route) {
        ("record", "/people/claims/{id}") => {
            "SELECT json_build_object('id',id::text) FROM people_claim_submissions WHERE company_id=1 ORDER BY id DESC LIMIT 1"
        }
        ("record", _) => {
            "SELECT json_build_object('id',id::text,'company_id','1') FROM people_leave_applications WHERE company_id=1 ORDER BY id DESC LIMIT 1"
        }
        ("employee", _) => {
            "SELECT json_build_object('id',id::text,'company_id','1') FROM people_workforce_employments WHERE company_id=1 AND employment_end IS NULL ORDER BY id LIMIT 1"
        }
        ("profile", _) => {
            "SELECT json_build_object('id',id::text,'company_id','1') FROM people_skill_profiles WHERE company_id=1 ORDER BY id DESC LIMIT 1"
        }
        ("requests", route) if route.starts_with("/people/training/requests/") => {
            "SELECT json_build_object('id',id::text) FROM people_training_needs WHERE company_id=1 AND status<>'draft' ORDER BY id DESC LIMIT 1"
        }
        ("runs", _) => {
            "SELECT json_build_object('run_id',id::text,'company_id','1') FROM people_payroll_setup_snapshots WHERE company_id=1 ORDER BY id LIMIT 1"
        }
        ("punches", _) => {
            "SELECT json_build_object('employee_id',s.employee_id::text,'date',to_char(s.on_date,'YYYY-MM-DD'),'company_id','1') FROM people_attendance_daily_summaries s WHERE s.company_id=1 ORDER BY EXISTS(SELECT 1 FROM people_attendance_punch_changes c WHERE c.day_id=s.id) DESC, s.id DESC LIMIT 1"
        }
        _ => return None,
    })
}

/// Every People page with a History control, at an address of Company 001.
async fn pages(db: &Db, catalog: &Catalog) -> Result<Vec<Page>> {
    let declared = history::pages(catalog).map_err(fail)?;
    let mut pages = Vec::new();
    for entry in catalog.entries::<Route>(ROUTES).map_err(fail)? {
        let route = entry.get::<Route>().map_err(fail)?;
        if route.method != Method::Get {
            continue;
        }
        let Some(page) = declared.get(&(route.service, route.operation)) else {
            continue;
        };
        if !page.service.starts_with("people/") || !page.is_shown() {
            continue;
        }
        // The chooser and the list of requests open no record.
        if matches!(
            route.path,
            "/people/references" | "/people/training/requests"
        ) {
            continue;
        }
        let address = match record_address(route.operation, route.path) {
            Some(sql) => match db.get().await?.query_opt(sql, &[]).await? {
                Some(row) => row.get(0),
                None => {
                    println!("     {} has no record here", route.path);
                    continue;
                }
            },
            None if route.path.contains("{company_id}")
                || matches!(&page.shows, history::Shows::Owner { query, .. } if query.contains(&"company_id")) =>
            {
                json!({"company_id": "1"})
            }
            None => json!({}),
        };
        pages.push(Page {
            declared: page,
            operation: route.operation,
            route: route.path,
            access: &route.access,
            address: serde_json::from_value(address).map_err(fail)?,
        });
    }
    Ok(pages)
}

/// Gives an account exactly these People permissions, a desk in `company`
/// alone, and the audit permission only when `audit` says so.
async fn give(
    db: &Db,
    keys: &[&'static str],
    (tenant, user, company): (i64, i64, i64),
    audit: bool,
    held: impl Fn(&str) -> bool,
) -> Result<()> {
    let client = db.get().await?;
    let mut grants: Vec<(&str, bool)> = keys.iter().map(|key| (*key, held(key))).collect();
    grants.extend([
        (AUDIT, audit),
        (bilibi_company::TENANT_WIDE, false),
        ("admin.person.list", true),
        ("admin.person.view", true),
        ("admin.affiliation.list", true),
        ("admin.company.view", true),
    ]);
    for (key, allowed) in grants {
        client
            .execute(
                "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) VALUES($1,$2,$3,$4) \
                 ON CONFLICT (tenant_id,user_id,capability) DO UPDATE SET is_allowed=$4, reach='all'",
                &[&tenant, &user, &key, &allowed],
            )
            .await?;
    }
    client
        .execute(
            "UPDATE users SET all_desks=false WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &user],
        )
        .await?;
    client
        .execute(
            "DELETE FROM user_desks WHERE tenant_id=$1 AND user_id=$2 AND company_id<>$3",
            &[&tenant, &user, &company],
        )
        .await?;
    client
        .execute(
            "INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            &[&tenant, &user, &company],
        )
        .await?;
    Ok(())
}

/// Whether none of `rows` answers `sql`, which counts the ones that should
/// not be there.
async fn none(db: &Db, sql: &str, rows: &[i64], employee: i64) -> Result<bool> {
    let count: i64 = db
        .get()
        .await?
        .query_one(sql, &[&rows, &employee])
        .await?
        .get(0);
    Ok(count == 0)
}

/// An employee with the self-service permissions only: their own records and
/// nobody else's.
async fn employee(
    db: &mut Db,
    proof: &mut Proof,
    pages: &[Page],
    account: &Account<'_>,
) -> Result<()> {
    let Some(me) = db
        .get()
        .await?
        .query_opt(
            "SELECT e.id FROM people_workforce_employments e JOIN users u ON u.tenant_id=e.tenant_id \
             AND u.person_id=e.person_id WHERE e.tenant_id=1 AND e.company_id=1 AND u.id=$1",
            &[&account.scope.user()],
        )
        .await?
    else {
        println!("     has no employment here");
        return Ok(());
    };
    let me: i64 = me.get(0);
    for page in pages {
        let own_page = matches!(
            (page.operation, page.route),
            ("my" | "record", _) | ("requests", "/people/training/requests/{id}")
        );
        if !own_page {
            proof.check(
                &format!("{} is refused", page.name()),
                account.trail(db, page).await?.is_none(),
            );
        }
    }
    for (route, table) in [
        ("/people/claims/{id}", "people_claim_submissions"),
        ("/people/leave/requests/{id}", "people_leave_applications"),
        ("/people/training/requests/{id}", "people_training_needs"),
    ] {
        let Some(page) = pages.iter().find(|page| page.route == route) else {
            continue;
        };
        for mine in [true, false] {
            let row = db
                .get()
                .await?
                .query_opt(
                    &format!(
                        "SELECT id::text FROM {table} WHERE company_id=1 AND (employee_id=$1)=$2 ORDER BY id DESC LIMIT 1"
                    ),
                    &[&me, &mine],
                )
                .await?;
            let Some(row) = row else { continue };
            let shown = account
                .panel(db, &page.at("id", row.get(0)))
                .await?
                .is_some();
            proof.check(
                &format!(
                    "{route}: {}",
                    if mine {
                        "their own opens"
                    } else {
                        "a colleague's is refused"
                    }
                ),
                shown == mine,
            );
        }
    }
    for (route, kind, table) in [
        (
            "/people/attendance/my",
            "people_attendance_correction",
            "people_attendance_corrections",
        ),
        (
            "/people/performance/my",
            "people_performance_responses",
            "people_performance_responses",
        ),
    ] {
        let Some(page) = pages.iter().find(|page| page.route == route) else {
            continue;
        };
        let seen = ids(&account.trail(db, page).await?.unwrap_or_default(), kind);
        let others = format!("SELECT count(*) FROM {table} WHERE id=ANY($1) AND employee_id<>$2");
        proof.check(
            &format!("{route}: {} of their own, no other", seen.len()),
            none(db, &others, &seen, me).await?,
        );
    }
    Ok(())
}

async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let app = bilibi_web::App::new(&pool, "https://people.localhost").map_err(fail)?;
    let grants = app.services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let keys: Vec<&'static str> = grants
        .vocabulary()
        .capabilities
        .keys()
        .copied()
        .filter(|key| key.starts_with("people."))
        .collect();
    // Opens a page and changes nothing. A self permission also writes.
    let view = |key: &str| key.ends_with(".view") && !key.contains(".self.");
    let own = |key: &str| {
        key.contains(".self.")
            || matches!(
                key,
                "people.claims.submit" | "people.training.requests.submit"
            )
    };
    let company = crate::COMPANY;
    let editor = (crate::TENANT, crate::MANAGER, company);
    give(db, &keys, editor, false, |_| true).await?;
    give(
        db,
        &keys,
        (crate::TENANT, crate::VIEWER, company),
        false,
        view,
    )
    .await?;
    give(
        db,
        &keys,
        (crate::TENANT, crate::STAFF, company),
        true,
        view,
    )
    .await?;
    give(
        db,
        &keys,
        (crate::TENANT, crate::CONTRACTOR, crate::OTHER_COMPANY),
        false,
        |_| true,
    )
    .await?;
    let foreigner = Account::sign_in(&app, db, "manager@other.example.test")
        .await?
        .scope
        .user();
    give(
        db,
        &keys,
        (OTHER_TENANT, foreigner, crate::OTHER_TENANT_COMPANY),
        false,
        |_| true,
    )
    .await?;
    db.get()
        .await?
        .execute(
            "UPDATE users SET person_id=$1 WHERE tenant_id=1 AND id=$2 AND person_id IS DISTINCT FROM $1",
            &[&crate::MANAGER_PERSON, &crate::MANAGER],
        )
        .await?;

    let manager = Account::sign_in(&app, db, "manager@example.test").await?;
    let viewer = Account::sign_in(&app, db, "viewer@example.test").await?;
    let auditor = Account::sign_in(&app, db, "staff@example.test").await?;
    let contractor = Account::sign_in(&app, db, "contractor@example.test").await?;
    let other = Account::sign_in(&app, db, "manager@other.example.test").await?;
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let pages = pages(db, &catalog).await?;
    let mut proof = Proof::default();

    println!("-- every page");
    for page in &pages {
        let name = page.name();
        let trail = match manager.trail(db, page).await {
            Ok(Some(trail)) => trail,
            // A page of records has no History before the first one.
            Ok(None) => {
                println!("     {name} has no record here");
                continue;
            }
            Err(error) => {
                proof.check(&format!("{name}: {error}"), false);
                continue;
            }
        };
        let panel = manager.panel(db, page).await?;
        let drawn = panel.as_deref().unwrap_or("");
        let count = drawn
            .split("History (")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .unwrap_or("0")
            .to_owned();
        proof.check(
            &format!("{name}: an editor without the audit permission sees {count}"),
            panel.is_some(),
        );
        proof.check(
            &format!("{name}: every change names the record it is to"),
            trail.sets.iter().all(|set| {
                let names = set.name.iter().chain(set.filter.keys());
                !set.title.is_empty() && names.into_iter().all(|name| !trail.hidden.contains(name))
            }),
        );
        let opens = viewer.opens(db, page).await?;
        proof.check(
            &format!(
                "{name}: a view-only person, who {} the page, is refused",
                if opens { "opens" } else { "may not open" }
            ),
            viewer.panel(db, page).await?.is_none() && viewer.ai(db, page).await?.is_none(),
        );
        for (who, account) in [("another company", &contractor), ("another tenant", &other)] {
            let seen = account.trail(db, page).await?;
            proof.check(
                &format!("{name}: an editor of {who} sees nothing of it"),
                match &seen {
                    None => account.panel(db, page).await?.is_none(),
                    // The page has no company of its own: they see their own.
                    Some(seen) => page.at_the_desk() && records(seen).is_disjoint(&records(&trail)),
                },
            );
        }
        let answer = manager.ai(db, page).await?;
        proof.check(
            &format!("{name}: AI reads it for the editor"),
            answer.is_some(),
        );
        // Where a punch was made is not on the page; where a location is, is.
        let repeated: &[&str] = if page.operation == "locations" {
            &["actor_user_id", "request_key"]
        } else {
            &["actor_user_id", "request_key", "latitude", "longitude"]
        };
        proof.check(
            &format!("{name}: it repeats no withheld field"),
            !repeated
                .iter()
                .any(|field| drawn.contains(field) || answer.iter().any(|a| a.contains(field))),
        );
        if opens {
            // These pages list what the reader's place in the company
            // reaches, and the auditor here leads nobody.
            let reach = matches!(
                page.operation,
                "actions" | "assessments" | "plan-reviews" | "plans" | "reviews"
            );
            if !reach {
                proof.check(
                    &format!("{name}: an auditor who opens the page sees it without editing"),
                    auditor.trail(db, page).await?.is_some(),
                );
            }
        }
    }

    println!("-- a request that asks for more");
    let page = |operation: &str| pages.iter().find(|page| page.operation == operation);
    if let Some(shifts) = page("shifts") {
        for (label, value) in [
            ("another company", "2"),
            ("another tenant's company", "100"),
            ("two companies", "1,2"),
            ("SQL", "1' OR '1'='1"),
            ("no company", ""),
        ] {
            proof.check(
                &format!("{label} in the address is refused"),
                manager
                    .panel(db, &shifts.at("company_id", value))
                    .await?
                    .is_none(),
            );
        }
        let plain = manager.trail(db, shifts).await?.as_ref().map(records);
        proof.check(
            "a kind in the address adds nothing",
            manager
                .trail(db, &shifts.at("kinds", "people_payroll_items"))
                .await?
                .as_ref()
                .map(records)
                == plain,
        );
    }

    println!("-- a team");
    let me: Option<i64> = db
        .get()
        .await?
        .query_opt(
            "SELECT id FROM people_workforce_employments WHERE tenant_id=1 AND company_id=1 AND person_id=$1",
            &[&crate::MANAGER_PERSON],
        )
        .await?
        .map(|row| row.get(0));
    let Some(me) = me else {
        return Err(fail("the manager has no employment"));
    };
    // Whoever has the most to show here reports to the manager.
    db.get()
        .await?
        .execute(
            "UPDATE people_workforce_employments SET supervisor_employment_id=$1, status='active' \
             WHERE id=(SELECT employee_id FROM (SELECT employee_id FROM people_attendance_corrections \
               WHERE company_id=1 UNION ALL SELECT employee_id FROM people_attendance_roster_entries \
               WHERE company_id=1) r WHERE employee_id<>$1 GROUP BY 1 ORDER BY count(*) DESC LIMIT 1)",
            &[&me],
        )
        .await?;
    give(db, &keys, editor, false, |key| key != COMPANY_WIDE).await?;
    let lead = Account::sign_in(&app, db, "manager@example.test").await?;
    for (operation, kind, table) in [
        (
            "rosters",
            "people_attendance_roster_entry",
            "people_attendance_roster_entries",
        ),
        (
            "approvals",
            "people_attendance_correction",
            "people_attendance_corrections",
        ),
    ] {
        let Some(page) = page(operation) else {
            continue;
        };
        let seen = lead.trail(db, page).await?.unwrap_or_default();
        let outside = format!(
            "SELECT count(*) FROM {table} r JOIN people_workforce_employments e ON e.id=r.employee_id \
             WHERE r.id=ANY($1) AND e.supervisor_employment_id IS DISTINCT FROM $2"
        );
        proof.check(
            &format!(
                "a manager sees {} on {operation}, all of their own team",
                ids(&seen, kind).len()
            ),
            none(db, &outside, &ids(&seen, kind), me).await?
                && seen
                    .sets
                    .iter()
                    .all(|set| set.id.is_some() || set.filter.contains_key("employee_id")),
        );
    }

    for (user, email) in [
        (crate::MANAGER, "manager@example.test"),
        (crate::STAFF, "staff@example.test"),
    ] {
        println!("-- an employee, {email}");
        give(db, &keys, (crate::TENANT, user, company), false, own).await?;
        let account = Account::sign_in(&app, db, email).await?;
        employee(db, &mut proof, &pages, &account).await?;
    }

    println!("-- a page several permissions edit");
    let split = [
        (
            "employee",
            "people.workforce.employment.manage",
            "people_workforce_employment",
        ),
        (
            "policy",
            "people.skills.catalog.manage",
            "people_skill_action_type",
        ),
        (
            "records",
            "people.training.evidence.manage",
            "people_training_evidence",
        ),
        (
            "reviews",
            "people.performance.descriptions.manage",
            "people_performance_descriptions",
        ),
    ];
    for (operation, key, kind) in split {
        let Some(page) = page(operation) else {
            continue;
        };
        let kinds = async |db: &mut Db, held: bool| -> Result<BTreeSet<String>> {
            give(db, &keys, editor, false, |other| held || other != key).await?;
            let account = Account::sign_in(&app, db, "manager@example.test").await?;
            Ok(account
                .trail(db, page)
                .await?
                .unwrap_or_default()
                .sets
                .into_iter()
                .map(|set| set.kind)
                .collect())
        };
        let with = kinds(db, true).await?;
        if !with.contains(kind) {
            println!("     {operation} has no {kind} here");
            continue;
        }
        let without = kinds(db, false).await?;
        proof.check(
            &format!("without {key}, {} leaves out {kind} alone", page.route),
            with.difference(&without).collect::<Vec<_>>() == [kind],
        );
    }

    // The database is left as a browser proof needs it.
    give(db, &keys, editor, false, |_| true).await?;
    if proof.failed.is_empty() {
        println!("Page history walkthrough passed");
        Ok(())
    } else {
        Err(fail(format!(
            "{} checks failed: {:#?}",
            proof.failed.len(),
            proof.failed
        )))
    }
}

walkthrough_command!(
    "page-history",
    |url, _argument| async move { run(url).await }
);
