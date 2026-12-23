//! The tab strip shared by the Attendance settings pages.
use crate::{ALLOWANCES_MANAGE, CLOCKS_MANAGE};
use bilibi_database::{Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_tenancy::Scope;
use bilibi_ui::{Html, Tab, Tabs};
use tokio_postgres::GenericClient;

/// Path, tab id and label of every tab, in order.
const TABS: [(&str, &str, &str); 5] = [
    ("/people/attendance/rules", "attendance-rules-tab", "Rules"),
    (
        "/people/attendance/rules/allowances",
        "attendance-allowances-tab",
        "Allowance rules",
    ),
    (
        "/people/attendance/rules/shifts",
        "attendance-shifts-tab",
        "Shift templates",
    ),
    (
        "/people/attendance/rules/locations",
        "attendance-locations-tab",
        "Clocking locations",
    ),
    (
        crate::time_clocks_web::PATH,
        "attendance-clocks-tab",
        "Time clocks",
    ),
];

/// The tabs that need their own permission in the chosen company.
#[derive(Clone, Copy, Default)]
pub(crate) struct Held {
    allowances: bool,
    clocks: bool,
}
impl Held {
    pub(crate) async fn read(
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company: Option<i64>,
    ) -> Self {
        let Some(company) = company else {
            return Self::default();
        };
        Self {
            allowances: authorization::allowed(client, scope, company, ALLOWANCES_MANAGE).await,
            clocks: authorization::allowed(client, scope, company, CLOCKS_MANAGE).await,
        }
    }

    /// The strip with `current` (a path) selected; links keep the company.
    pub(crate) fn strip(self, current: &str, company: Option<i64>) -> Result<Html> {
        let query = company
            .map(|id| format!("?company_id={id}"))
            .unwrap_or_default();
        let shown: Vec<_> = TABS
            .iter()
            .filter(|(path, id, _)| {
                *path == current
                    || match *id {
                        "attendance-allowances-tab" => self.allowances,
                        "attendance-clocks-tab" => self.clocks,
                        _ => true,
                    }
            })
            .map(|(path, id, label)| (format!("{path}{query}"), *path, *id, *label))
            .collect();
        let tabs = shown
            .iter()
            .map(|(href, path, id, label)| {
                let mut tab = Tab::patch(href, label, *path == current);
                tab.id = id;
                tab
            })
            .collect();
        Html::render(&Tabs {
            id: "attendance-rules-tabs",
            label: "Attendance rules",
            tabs,
            ..Tabs::default()
        })
        .map_err(|_| Error::Internal)
    }
}
