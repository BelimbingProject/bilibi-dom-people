//! What reference data adds to the shared catalogs (Bilimbi
//! `Bilimbi.People.ReferenceData.Contributions`): the module descriptor with
//! its migration, facade and page services, the `people.references.manage`
//! capability, the two routes of `priv/web_routes.exs` and the Settings ›
//! People references menu leaf.
use crate::{ReferenceData, MODULE, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, VocabularyContribution, VOCABULARY};
use bilibi_database::MutationBoundary;
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES},
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;

/// Reads a company's reference entries through AI Connect.
pub const VIEW: &str = "people.references.view";
/// Adds entries, aliases and calendar exceptions, and opens the page.
pub const MANAGE: &str = "people.references.manage";

/// The company chooser, and the page of one company's references.
pub const REFERENCES_PATH: &str = "/people/references";
pub(crate) const COMPANY_REFERENCES_PATH: &str = "/people/companies/{company_id}/references";

/// The registry service ID of the module's pages.
pub(crate) const PAGES: &str = "people/reference_data.pages";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Module {
        id: MODULE,
        layer: Layer::Domains,
        dependencies: &[
            "base/agent_api", "base/authz", "base/database", "base/menu", "base/module_registry",
            "base/ports", "base/tenancy", "base/ui", "core/company", "people/settings", "people/workforce",
        ],
        migrations: &[(
            "people-reference-data-001-references",
            include_str!("../migrations/001-references.sql"),
        )],
        services: &[
            Service {
                id: SERVICE,
                factory: |services| {
                    let facade = Arc::new(ReferenceData::new(
                        services.get::<MutationBoundary>("base/database.mutations")?,
                    ));
                    crate::agent::bind(facade.clone())?;
                    Ok(facade)
                },
            },
            Service {
                id: PAGES,
                factory: |services| {
                    Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(
                        crate::web::Pages::new(
                            services.get(SERVICE)?,
                            services.get(bilibi_agent_api::page::SERVICE)?,
                        ),
                    ))))
                },
            },
        ],
    }
}

// The Authz domain `people` is declared by Workforce; `manage` is a verb Base
// already declares.
inventory::submit! {
    Contribution::new(VOCABULARY, "people/reference_data.vocabulary", provenance!(), &VocabularyContribution {
        domains: &[],
        verbs: &[],
        capabilities: &[C::tenant(VIEW), C::tenant(MANAGE)],
        roles: &[bilibi_authz::RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &[VIEW, MANAGE] }, bilibi_authz::RoleDefinition::staff(&[VIEW, MANAGE])],
        system_principals: &[],
    })
}

// Entries, aliases and calendar exceptions share one operation each with AI Connect.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
        service: PAGES,
        contracts: &[
            ("create_entry", "people.reference_data.entry.create"),
            ("add_alias", "people.reference_data.alias.add"),
            ("create_exception", "people.reference_data.exception.create"),
        ],
        pending: Pending::None,
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "people/reference_data.references", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: REFERENCES_PATH, service: PAGES, operation: "references",
        access: Access::Capability(MANAGE), framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "people/reference_data.company_references", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Tenant,
        method: Method::Get, path: COMPANY_REFERENCES_PATH, service: PAGES, operation: "references",
        access: Access::Capability(MANAGE), framed: true,
    })
}

// Settings › People references: Bilimbi's `people.settings.references`, icon
// `clipboard-document-list`, order 10, under the `people.settings` group that
// `people/settings` contributes.
bilibi_menu::contribute!(
    "people/reference_data",
    MenuItem::page(
        "people.settings.references",
        "People references",
        REFERENCES_PATH
    )
    .icon("clipboard-document-list")
    .under("people.settings")
    .requires(Requirement::Capability(MANAGE))
    .order(10)
);

inventory::submit! {
    Contribution::new(bilibi_ports::PORTS, "people/reference_data.employment_types", provenance!(), &bilibi_ports::Port { provider: &crate::port::EmploymentTypes })
}
