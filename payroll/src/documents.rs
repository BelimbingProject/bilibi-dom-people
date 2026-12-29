//! Bilimbi Payroll.DocumentOwner: re-read final frozen data before rendering.
//! Keep the owner ID and this concrete type's name stable: Artifacts persists both.
use crate::{
    replay,
    store::{self, Kind},
    Document, Payroll, PayrollError, Result, MANAGE, VIEW,
};
use bilibi_artifacts::{
    self as artifacts, pdf, Operation, Owner, PdfDataFuture, PdfOwner, Reference, RenderFuture,
};
use bilibi_database::{Db, Error};
use bilibi_party_ids::OrganisationId;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::{ProofFuture, Scope};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) struct DocumentOwner {}
impl Owner for DocumentOwner {
    fn owner_id(&self) -> &'static str {
        "people/payroll"
    }
    fn authorize<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        company: OrganisationId,
        operation: Operation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if scope.impersonator().is_some() {
                return Err(Error::Forbidden);
            }
            let capability = if operation == Operation::Read {
                VIEW
            } else {
                MANAGE
            };
            let summary =
                authorization::authorize_company_proof(client, scope, company.get(), capability)
                    .await
                    .map_err(|error| match error {
                        bilibi_people_workforce::WorkforceError::Failed(error) => error,
                        _ => Error::Forbidden,
                    })?;
            if summary.archived {
                return Err(Error::Forbidden);
            }
            if operation == Operation::Purge && reference.is_none() {
                return Ok(());
            }
            let run = reference.and_then(reference_run).ok_or(Error::NotFound)?;
            client.query_opt("SELECT id FROM people_payroll_decisions WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3 AND outcome IN ('approved','finished')", &[&scope.tenant(), &company.get(), &run])
                .await?.ok_or(Error::NotFound)?;
            Ok(())
        })
    }
}
impl PdfOwner for DocumentOwner {
    type PdfData = pdf::Document;

    fn pdf_data<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        company: OrganisationId,
        reference: &'a Reference,
        data: &'a Value,
    ) -> PdfDataFuture<'a, Self::PdfData> {
        Box::pin(async move {
            let employee = match data.get("employee_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .filter(|id| *id > 0)
                        .ok_or(artifacts::Error::InvalidDocument)?,
                ),
            };
            // Ignore caller-supplied currency, digest, lines and totals. Only
            // the employee selection is input; all printed facts are re-read.
            let frozen = self
                .frozen(client, scope, company, reference, employee)
                .await
                .map_err(artifact_error)?;
            if let Some(identity) = &frozen.identity {
                return frozen.named_pdf(identity, employee);
            }
            // Existing calculations have no historical names. Preserve their
            // original rendering rather than substitute today's identities.
            let mut blocks = vec![
                pdf::Block::Text(format!("Currency: {}", frozen.currency)),
                pdf::Block::Text(format!("Calculation: {}", frozen.digest)),
            ];
            // A version 1 result prints as it always has: it was issued that way.
            let rounded = frozen.result.version > 1;
            // A rounded amount carries its currency's decimals as its scale.
            let places = frozen
                .result
                .lines
                .first()
                .and_then(|line| replay::decimal(&line.amount).ok())
                .map_or(0, |amount| amount.scale());
            let shown = |figure: &str| match replay::decimal(figure) {
                Ok(figure) if rounded => bilibi_locale::money_in_full(figure, places),
                _ => figure.to_owned(),
            };
            for line in frozen.result.lines {
                if let (Some(code), Some(wages)) = (&line.statutory_code, &line.wages) {
                    blocks.push(pdf::Block::Text(format!(
                        "Employee {} / {} / {} on {}: {}",
                        line.employee_id,
                        code,
                        line.direction,
                        shown(wages),
                        shown(&line.amount)
                    )));
                    continue;
                }
                let rate = line
                    .rate
                    .as_deref()
                    .ok_or(artifacts::Error::InvalidDocument)?;
                let operands = match line.hourly_minutes {
                    Some(minutes) => format!("({minutes} min / 60) x {rate}"),
                    None => format!(
                        "{} x {}",
                        line.units
                            .as_deref()
                            .ok_or(artifacts::Error::InvalidDocument)?,
                        shown(rate)
                    ),
                };
                blocks.push(pdf::Block::Text(format!(
                    "Employee {} / item {} / {}: {} = {}",
                    line.employee_id,
                    line.item_id.ok_or(artifacts::Error::InvalidDocument)?,
                    line.direction,
                    operands,
                    shown(&line.amount)
                )));
            }
            for total in frozen.result.totals {
                blocks.push(pdf::Block::Text(format!(
                    "Employee {}: earnings {}, deductions {}, net {}, employer {}",
                    total.employee_id,
                    shown(&total.earning),
                    shown(&total.deduction),
                    shown(&total.net),
                    shown(&total.employer)
                )));
            }
            Ok(pdf::Document {
                title: format!("Payroll {} - run {}", reference.kind, reference.subject),
                metadata: pdf::Metadata::default(),
                blocks,
            })
        })
    }

    fn render_pdf(&self, document: Self::PdfData) -> RenderFuture<'_> {
        Box::pin(async move { pdf::render(&document) })
    }
}
fn reference_run(reference: &Reference) -> Option<i64> {
    if !matches!(reference.kind.as_str(), "report" | "payslip") {
        return None;
    }
    reference.subject.parse::<i64>().ok().filter(|id| *id > 0)
}
fn artifact_error(error: PayrollError) -> artifacts::Error {
    match error {
        PayrollError::NotFound => artifacts::Error::NotFound,
        PayrollError::InvalidDocument => artifacts::Error::InvalidDocument,
        PayrollError::Failed(error) => artifacts::Error::Database(error),
        _ => artifacts::Error::Database(Error::Forbidden),
    }
}
#[derive(Deserialize)]
struct Line {
    employee_id: i64,
    item_id: Option<i64>,
    statutory_code: Option<String>,
    wages: Option<String>,
    direction: String,
    units: Option<String>,
    hourly_minutes: Option<i32>,
    rate: Option<String>,
    amount: String,
}
#[derive(Deserialize)]
struct Total {
    employee_id: i64,
    earning: String,
    deduction: String,
    employer: String,
    net: String,
}
#[derive(Deserialize)]
struct FrozenResult {
    version: u32,
    lines: Vec<Line>,
    totals: Vec<Total>,
}
struct Identity {
    company: String,
    employees: std::collections::BTreeMap<i64, (String, String)>,
    period: crate::Period,
    items: std::collections::BTreeMap<i64, String>,
}
struct Frozen {
    identity: Option<Identity>,
    currency: String,
    digest: String,
    result: FrozenResult,
}
impl Frozen {
    fn named_pdf(
        &self,
        identity: &Identity,
        employee: Option<i64>,
    ) -> artifacts::Result<pdf::Document> {
        let name = |id: i64| {
            identity
                .employees
                .get(&id)
                .map(|(label, _)| label.clone())
                .ok_or(artifacts::Error::InvalidDocument)
        };
        let period = &identity.period;
        let title = if employee.is_some() {
            "Payslip"
        } else {
            "Payroll report"
        };
        let mut blocks = vec![pdf::Block::Text(identity.company.clone())];
        if let Some(id) = employee {
            blocks.push(pdf::Block::Text(name(id)?));
        }
        blocks.push(pdf::Block::Text(format!(
            "Period {}   {} to {}   Pay date {}",
            period.code, period.starts_on, period.ends_on, period.pay_on
        )));
        let places = self
            .result
            .totals
            .first()
            .and_then(|t| replay::decimal(&t.net).ok())
            .ok_or(artifacts::Error::InvalidDocument)?
            .scale();
        let shown = |s: &str| {
            replay::decimal(s)
                .map(|d| bilibi_locale::money_in_full(d, places))
                .map_err(|_| artifacts::Error::InvalidDocument)
        };
        let mut rows = Vec::new();
        for line in &self.result.lines {
            let (item, detail) =
                if let (Some(code), Some(wages)) = (&line.statutory_code, &line.wages) {
                    (code.clone(), format!("Wages {}", shown(wages)?))
                } else {
                    let item = line
                        .item_id
                        .and_then(|id| identity.items.get(&id))
                        .ok_or(artifacts::Error::InvalidDocument)?;
                    let rate = shown(
                        line.rate
                            .as_deref()
                            .ok_or(artifacts::Error::InvalidDocument)?,
                    )?;
                    let units = match line.hourly_minutes {
                        Some(m) => format!("({m} min / 60)"),
                        None => replay::decimal(
                            line.units
                                .as_deref()
                                .ok_or(artifacts::Error::InvalidDocument)?,
                        )
                        .map_err(|_| artifacts::Error::InvalidDocument)?
                        .normalize()
                        .to_string(),
                    };
                    (item.clone(), format!("{units} x {rate}"))
                };
            let kind = match line.direction.as_str() {
                "earning" => "Earning",
                "deduction" => "Deduction",
                "employer" => "Employer",
                _ => return Err(artifacts::Error::InvalidDocument),
            };
            let mut cells = vec![
                item,
                kind.into(),
                detail,
                format!("{:>14}", shown(&line.amount)?),
            ];
            if employee.is_none() {
                cells.insert(0, name(line.employee_id)?);
            }
            rows.push(cells);
        }
        let mut headers = vec![
            "Pay item".into(),
            "Type".into(),
            "Calculation".into(),
            format!("Amount ({})", self.currency),
        ];
        if employee.is_none() {
            headers.insert(0, "Employee".into());
        }
        blocks.push(pdf::Block::Table { headers, rows });
        let mut headers = vec![
            "Earnings".into(),
            "Deductions".into(),
            "Employer".into(),
            "Net pay".into(),
        ];
        if employee.is_none() {
            headers.insert(0, "Employee".into());
        }
        let mut rows = Vec::new();
        for t in &self.result.totals {
            let mut cells = Vec::new();
            if employee.is_none() {
                cells.push(name(t.employee_id)?);
            }
            for amount in [&t.earning, &t.deduction, &t.employer, &t.net] {
                cells.push(format!("{:>14}", shown(amount)?));
            }
            rows.push(cells);
        }
        blocks.push(pdf::Block::Table { headers, rows });
        Ok(pdf::Document {
            title: title.into(),
            metadata: pdf::Metadata::default(),
            blocks,
        })
    }
}
impl DocumentOwner {
    /// Read the frozen result and its final outcome in one snapshot.
    async fn frozen(
        &self,
        client: &dyn bilibi_tenancy::ReadClient,
        scope: &Scope,
        company: OrganisationId,
        reference: &Reference,
        employee: Option<i64>,
    ) -> Result<Frozen> {
        // As in Bilimbi document_data, generating also needs view permission.
        self.authorize(client, scope, company, Operation::Read, Some(reference))
            .await?;
        let run = reference_run(reference).ok_or(PayrollError::NotFound)?;
        let row = client.query_opt("SELECT r.currency,c.digest,c.snapshot->'result',c.snapshot->'company',c.snapshot->'employees',r.snapshot->'period',r.snapshot->'items' FROM people_payroll_setup_snapshots r JOIN people_payroll_calculations c ON c.tenant_id=r.tenant_id AND c.company_id=r.company_id AND c.run_id=r.id JOIN people_payroll_decisions d ON d.tenant_id=r.tenant_id AND d.company_id=r.company_id AND d.run_id=r.id WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3 AND d.outcome IN ('approved','finished')", &[&scope.tenant(), &company.get(), &run]).await?.ok_or(PayrollError::NotFound)?;
        let mut result: FrozenResult =
            serde_json::from_value(row.get(2)).map_err(|_| PayrollError::InvalidDocument)?;
        match (reference.kind.as_str(), employee) {
            ("report", None) => {}
            ("payslip", Some(id)) if result.totals.iter().any(|t| t.employee_id == id) => {
                result.lines.retain(|l| l.employee_id == id);
                result.totals.retain(|t| t.employee_id == id);
            }
            _ => return Err(PayrollError::InvalidDocument),
        }
        let identity = if let Some(company) = row.get::<_, Option<Value>>(3) {
            let items: Vec<crate::Item> = store::decode(row.get(6))?;
            Some(Identity {
                company: store::decode(company)?,
                employees: store::decode(row.get(4))?,
                period: store::decode(row.get(5))?,
                items: items.into_iter().map(|item| (item.id, item.name)).collect(),
            })
        } else {
            None
        };
        Ok(Frozen {
            identity,
            currency: row.get(0),
            digest: row.get(1),
            result,
        })
    }
}
impl From<artifacts::Error> for PayrollError {
    fn from(error: artifacts::Error) -> Self {
        match error {
            artifacts::Error::Database(error) => error.into(),
            artifacts::Error::Sql(error) => error.into(),
            artifacts::Error::NotFound => Self::NotFound,
            artifacts::Error::InvalidDocument | artifacts::Error::InvalidPdf => {
                Self::InvalidDocument
            }
            artifacts::Error::Policy => Self::ArtifactPolicy,
            other => Self::ArtifactFailed(other),
        }
    }
}
impl Payroll {
    pub(crate) async fn preview_document(
        &self,
        client: &dyn bilibi_tenancy::ReadClient,
        scope: &Scope,
        company: i64,
        run: i64,
        kind: &str,
        employee: Option<i64>,
    ) -> Result<()> {
        let company_id = OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?;
        let owner = DocumentOwner {};
        let reference = Reference {
            subject: run.to_string(),
            kind: kind.into(),
        };
        owner
            .frozen(client, scope, company_id, &reference, employee)
            .await?;
        Ok(())
    }

    pub(crate) async fn prepare_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run: i64,
        kind: &str,
        employee: Option<i64>,
    ) -> Result<String> {
        let company_id = OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?;
        let owner = DocumentOwner {};
        let reference = Reference {
            subject: run.to_string(),
            kind: kind.into(),
        };
        {
            let c = db.get().await.map_err(Error::from)?;
            self.authorize(&**c, scope, company, MANAGE).await?;
            // Refuse invalid selections before reserving or writing any bytes.
            owner
                .frozen(&**c, scope, company_id, &reference, employee)
                .await?;
        }
        let metadata = self
            .artifacts
            .for_owner(scope, company_id, &owner)
            .generate_pdf(db, reference, &json!({"employee_id": employee}))
            .await?;
        Ok(metadata.id)
    }

    pub(crate) async fn record_document_in(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        run: i64,
        kind: &str,
        employee: Option<i64>,
        artifact_id: &str,
    ) -> Result<Document> {
        self.guard(tx, scope, company, MANAGE).await?;
        self.authorize(tx.sql(), scope, company, VIEW).await?;
        store::run_for_update(tx.sql(), scope, company, run).await?;
        if tx.sql().query_opt("SELECT id FROM people_payroll_decisions WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3 AND outcome IN ('approved','finished')", &[&scope.tenant(), &company, &run]).await?.is_none() {
            return Err(PayrollError::NotFound);
        }
        store::insert(
            tx,
            scope,
            company,
            Kind::Document,
            json!({"run_id": run, "employee_id": employee, "artifact_id": artifact_id, "kind": kind}),
        )
        .await
    }

    /// Artifacts reserves and publishes outside the business transaction. A
    /// failed provenance link leaves tracked bytes for expiry/recovery.
    pub async fn generate_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        run: i64,
        kind: &str,
        employee: Option<i64>,
    ) -> Result<Document> {
        let artifact_id = self
            .prepare_document(db, scope, company, run, kind, employee)
            .await?;
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .begin(
                c,
                scope,
                company,
                MANAGE,
                "people.payroll.generate_document",
            )
            .await?;
        let document = self
            .record_document_in(&mut tx, scope, company, run, kind, employee, &artifact_id)
            .await?;
        tx.commit().await?;
        Ok(document)
    }
    /// Every read rechecks access and requires a finished or approved run.
    /// Artifacts also checks expiry, lifecycle, private file mode, length and SHA-256.
    pub async fn read_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        artifact_id: &str,
    ) -> Result<artifacts::Document> {
        {
            let c = db.get().await.map_err(Error::from)?;
            self.authorize(&**c, scope, company, VIEW).await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?,
                &DocumentOwner {},
            )
            .read(db, artifact_id)
            .await?)
    }
    pub async fn purge(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
    ) -> Result<artifacts::Recovery> {
        {
            let c = db.get().await.map_err(Error::from)?;
            self.authorize(&**c, scope, company, MANAGE).await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?,
                &DocumentOwner {},
            )
            .purge_expired(db)
            .await?)
    }
    pub async fn purge_holds(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<artifacts::PurgeHold>> {
        let c = db.get().await.map_err(Error::from)?;
        self.authorize(&**c, scope, company, MANAGE).await?;
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?,
                &DocumentOwner {},
            )
            .list_purge_holds(c)
            .await?)
    }
    pub async fn retry_purge(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        artifact_id: &str,
    ) -> Result<()> {
        {
            let c = db.get().await.map_err(Error::from)?;
            self.authorize(&**c, scope, company, MANAGE).await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company).map_err(|_| PayrollError::NotFound)?,
                &DocumentOwner {},
            )
            .retry_purge(db, artifact_id)
            .await?)
    }
}
