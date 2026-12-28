//! Bilimbi Performance.Contributions and performance web routes.
use crate::{Performance, MODULE, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, VocabularyContribution, VOCABULARY};
use bilibi_database::MutationBoundary;
use bilibi_module_registry::{Contribution, Layer, Module, Provenance, Service};
use std::sync::Arc;

pub const VIEW: &str = "people.performance.view";
pub const DESCRIPTIONS_MANAGE: &str = "people.performance.descriptions.manage";
pub const KPIS_SUBMIT: &str = "people.performance.kpis.submit";
pub const KPIS_REVIEW: &str = "people.performance.kpis.review";
pub const KPIS_APPROVE: &str = "people.performance.kpis.approve";
pub const REVIEWS_SUBMIT: &str = "people.performance.reviews.submit";
pub const REVIEWS_APPROVE: &str = "people.performance.reviews.approve";
pub const SELF_VIEW: &str = "people.performance.self.view";
pub const CAPABILITIES: [&str; 8] = [
    VIEW,
    DESCRIPTIONS_MANAGE,
    KPIS_SUBMIT,
    KPIS_REVIEW,
    KPIS_APPROVE,
    REVIEWS_SUBMIT,
    REVIEWS_APPROVE,
    SELF_VIEW,
];

inventory::submit! { Module {
    id: MODULE, layer: Layer::Domains,
    dependencies: &["base/agent_api", "base/authz", "base/database", "base/module_registry", "base/menu", "base/ui", "base/datetime", "base/tenancy", "core/company", "people/organisation", "people/settings", "people/skills", "people/workforce"],
    migrations: &[("people-performance-001-performance", include_str!("../migrations/001-performance.sql"))],
    services: &[Service {id: SERVICE, factory: |services| {
        let facade = Arc::new(Performance {
            mutations: services.get::<MutationBoundary>("base/database.mutations")?,
            workforce: services.get(bilibi_people_workforce::SERVICE)?,
            organisation: services.get(bilibi_people_organisation::SERVICE)?,
            skills: services.get(bilibi_people_skills::SERVICE)?,
        });
        crate::agent::bind(facade.clone())?;
        Ok(facade)
    }}, Service { id: PAGES, factory: |services| Ok(Arc::new(bilibi_ui::page::PageService::<bilibi_tenancy::Scope, bilibi_database::Error>(Arc::new(crate::web::Pages::new(services.get(SERVICE)?, services.get("base/datetime.display")?, services.get(bilibi_agent_api::page::SERVICE)?))))) }],
}}
inventory::submit! { Contribution::new(VOCABULARY, "people/performance.vocabulary", Provenance {module: MODULE, source: file!(), line: line!()}, &VocabularyContribution {
    domains: &["people"], verbs: &["submit", "review", "approve"],
    capabilities: &[C::tenant(VIEW), C::tenant(DESCRIPTIONS_MANAGE), C::tenant(KPIS_SUBMIT), C::tenant(KPIS_REVIEW), C::tenant(KPIS_APPROVE), C::tenant(REVIEWS_SUBMIT), C::tenant(REVIEWS_APPROVE), C::tenant(SELF_VIEW)],
    roles: &[
            bilibi_authz::RoleDefinition::extension("tenant_owner", &[VIEW, DESCRIPTIONS_MANAGE, KPIS_SUBMIT, KPIS_REVIEW, KPIS_APPROVE, REVIEWS_SUBMIT, REVIEWS_APPROVE, SELF_VIEW]),
            bilibi_authz::RoleDefinition::extension(bilibi_people_workforce::HR_ROLE, &[VIEW, DESCRIPTIONS_MANAGE, KPIS_REVIEW, KPIS_APPROVE, REVIEWS_APPROVE]),
            bilibi_authz::RoleDefinition::extension(bilibi_people_workforce::PEOPLE_MANAGER_ROLE, &[VIEW, KPIS_SUBMIT, KPIS_REVIEW, REVIEWS_SUBMIT]),
            bilibi_authz::RoleDefinition::staff(&[SELF_VIEW]),
        ], system_principals: &[],
})}

pub(crate) const PAGES: &str = "people/performance.pages";
use bilibi_module_registry::contributions::{
    Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES,
};
macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
inventory::submit! { Contribution::new(ROUTES, "people/performance.reviews", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/people/performance", service: PAGES, operation: "reviews", access: Access::Capability(VIEW), framed: true,
}) }
inventory::submit! { Contribution::new(ROUTES, "people/performance.my", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/people/performance/my", service: PAGES, operation: "my", access: Access::Capability(SELF_VIEW), framed: true,
}) }
inventory::submit! { Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
    service: PAGES,
    contracts: &[
        ("confirm_publication", "people.performance.description.draft"),
        ("confirm_publication", "people.performance.description.publish"),
        ("confirm_publication", "people.performance.kpi.define"),
        ("confirm_publication", "people.performance.target.propose"),
        ("confirm_publication", "people.performance.target.amend"),
        ("confirm_publication", "people.performance.target.review"),
        ("confirm_publication", "people.performance.target.publish"),
        ("confirm_publication", "people.performance.observation.record"),
        ("confirm_publication", "people.performance.observation.correct"),
        ("confirm_publication", "people.performance.review.draft"),
        ("confirm_publication", "people.performance.review.correct"),
        ("confirm_publication", "people.performance.review.release"),
        ("confirm_publication", "people.performance.response.record"),
    ],
    pending: Pending::None,
}) }
bilibi_menu::contribute!(
    "people/performance",
    bilibi_menu::MenuItem::page(
        "people.development.performance",
        "Performance reviews",
        "/people/performance"
    )
    .company_scoped()
    .under("people.development")
    .requires(bilibi_menu::Requirement::Capability(VIEW))
    .icon("clipboard-document-list")
    .order(100)
);
