//! Bilimbi Training.DocumentOwner and Participation's evidence operations.
//! Keep this concrete owner type stable: Artifacts persists its Rust name.
use crate::{
    participation, writable, Evidence, Result, Training, TrainingError, EVIDENCE_MANAGE,
    RECORDS_VIEW, RETENTION_MANAGE,
};
use bilibi_artifacts::{self as artifacts, Operation, Owner, Reference};
use bilibi_database::{Change, Db, Error};
use bilibi_party_ids::OrganisationId;
use bilibi_people_workforce::authorization;
use bilibi_tenancy::{ProofClient, ProofFuture, Scope};
use serde_json::json;

enum PassportLock {
    Company,
    Employment(&'static str),
}

pub(crate) struct DocumentOwner {
    passport_lock: Option<PassportLock>,
    workforce: std::sync::Arc<bilibi_people_workforce::Workforce>,
}
impl Training {
    pub(crate) fn document_owner(&self) -> DocumentOwner {
        DocumentOwner {
            passport_lock: None,
            workforce: self.workforce.clone(),
        }
    }
    pub(crate) fn passport_document_owner(
        &self,
        capability: Option<&'static str>,
    ) -> DocumentOwner {
        let mut owner = self.document_owner();
        owner.passport_lock =
            Some(capability.map_or(PassportLock::Company, PassportLock::Employment));
        owner
    }
}
impl Owner for DocumentOwner {
    fn owner_id(&self) -> &'static str {
        "people/training"
    }
    fn lock_for<'a>(
        &'a self,
        tx: &'a bilibi_database::MutationTransaction<'_>,
        scope: &'a Scope,
        company: OrganisationId,
        _operation: Operation,
        _references: &'a [Reference],
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            let Some(lock) = &self.passport_lock else {
                return Ok(());
            };
            writable(tx.sql(), scope, company.get())
                .await
                .map_err(|error| match error {
                    TrainingError::NotFound => Error::NotFound,
                    TrainingError::CompanyUnavailable | TrainingError::Unauthorized => {
                        Error::Forbidden
                    }
                    TrainingError::Failed(error) => error,
                    _ => Error::Internal,
                })?;
            if let PassportLock::Employment(capability) = lock {
                self.workforce
                    .lock_self_employee(tx, scope, company.get(), capability)
                    .await
                    .map_err(|error| match error {
                        bilibi_people_workforce::WorkforceError::Failed(error) => error,
                        _ => Error::Forbidden,
                    })?;
            }
            Ok(())
        })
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
            if operation == Operation::Purge && reference.is_none() {
                return permit(client, scope, company, RETENTION_MANAGE).await;
            }
            let reference = reference.ok_or(Error::Forbidden)?;
            match (reference.kind.as_str(), operation) {
                ("passport", Operation::Read | Operation::Create) => {
                    let (audience, employee) =
                        crate::PassportAudience::from_subject(&reference.subject)
                            .map_err(|_| Error::Forbidden)?;
                    permit(client, scope, company, audience.capability()).await?;
                    if operation == Operation::Create {
                        permit(client, scope, company, crate::PASSPORT_GENERATE).await?;
                    }
                    self.workforce
                        .prove_self_or_direct_report(
                            client,
                            scope,
                            company.get(),
                            employee,
                            audience == crate::PassportAudience::Team,
                        )
                        .await
                        .map_err(|_| Error::Forbidden)
                }
                ("passport", Operation::Delete) => {
                    permit(client, scope, company, RETENTION_MANAGE).await
                }
                ("evidence", Operation::Read | Operation::Create | Operation::Delete) => {
                    let fact_id = reference
                        .subject
                        .parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    let fact = client.query_opt("SELECT employee_id FROM people_training_attendance_facts WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&scope.tenant(), &company.get(), &fact_id]).await?.ok_or(Error::NotFound)?;
                    if operation == Operation::Read {
                        if permit(client, scope, company, RECORDS_VIEW).await.is_ok() {
                            return Ok(());
                        }
                        let employee = fact.get("employee_id");
                        for audience in [
                            crate::PassportAudience::SelfService,
                            crate::PassportAudience::Team,
                        ] {
                            if permit(client, scope, company, audience.capability())
                                .await
                                .is_ok()
                                && self
                                    .workforce
                                    .prove_self_or_direct_report(
                                        client,
                                        scope,
                                        company.get(),
                                        employee,
                                        audience == crate::PassportAudience::Team,
                                    )
                                    .await
                                    .is_ok()
                            {
                                return Ok(());
                            }
                        }
                        Err(Error::Forbidden)
                    } else {
                        permit(
                            client,
                            scope,
                            company,
                            if operation == Operation::Create {
                                EVIDENCE_MANAGE
                            } else {
                                RETENTION_MANAGE
                            },
                        )
                        .await
                    }
                }
                _ => Err(Error::Forbidden),
            }
        })
    }
}

async fn permit(
    client: &dyn ProofClient,
    scope: &Scope,
    company: OrganisationId,
    capability: &str,
) -> bilibi_database::Result<()> {
    let company = authorization::authorize_company_proof(client, scope, company.get(), capability)
        .await
        .map_err(|_| Error::Forbidden)?;
    if company.archived {
        return Err(Error::Forbidden);
    }
    Ok(())
}

impl artifacts::PdfOwner for DocumentOwner {
    type PdfData = artifacts::pdf::Document;

    fn pdf_data<'a>(
        &'a self,
        _client: &'a dyn bilibi_tenancy::ReadClient,
        _scope: &'a Scope,
        _company: OrganisationId,
        reference: &'a Reference,
        data: &'a serde_json::Value,
    ) -> artifacts::PdfDataFuture<'a, Self::PdfData> {
        Box::pin(async move {
            use artifacts::pdf::{Block, Document, Metadata};
            if reference.kind != "passport" {
                return Err(artifacts::Error::InvalidDocument);
            }
            let text = |key: &str| {
                data.get(key)
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .ok_or(artifacts::Error::InvalidDocument)
            };
            let employee_id = data
                .get("employee_id")
                .and_then(|v| v.as_i64())
                .ok_or(artifacts::Error::InvalidDocument)?;
            let rows = data
                .get("rows")
                .and_then(|v| v.as_array())
                .filter(|rows| rows.len() <= crate::PASSPORT_LIMIT)
                .ok_or(artifacts::Error::InvalidDocument)?;
            let rows = rows
                .iter()
                .map(|row| {
                    ["course", "session", "ends_at", "status"]
                        .iter()
                        .map(|key| {
                            row.get(*key)
                                .and_then(|v| v.as_str())
                                .map(str::to_owned)
                                .ok_or(artifacts::Error::InvalidDocument)
                        })
                        .collect::<std::result::Result<Vec<_>, _>>()
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(Document {
                title: "Training passport".into(), metadata: Metadata::default(),
                blocks: vec![Block::Text(text("employee")?), Block::Text(format!("Employee: {employee_id}")), Block::Text(format!("Generated: {}",text("generated")?)),
                    Block::Text("Latest attendance revisions at generation. Evidence remains attached to its original revision.".into()),
                    Block::Table { headers: ["Course","Session","Completed (UTC)","Attendance"].map(str::to_owned).to_vec(), rows }],
            })
        })
    }

    fn render_pdf(&self, document: Self::PdfData) -> artifacts::RenderFuture<'_> {
        Box::pin(async move { artifacts::pdf::render(&document) })
    }
}

impl From<artifacts::Error> for TrainingError {
    fn from(error: artifacts::Error) -> Self {
        match error {
            artifacts::Error::Database(error) => error.into(),
            artifacts::Error::NotFound => Self::NotFound,
            artifacts::Error::InvalidPdf | artifacts::Error::InvalidDocument => Self::InvalidPdf,
            artifacts::Error::Policy => Self::ArtifactPolicy,
            artifacts::Error::UnsupportedText => Self::UnsupportedPassportText,
            other => Self::ArtifactFailed(other),
        }
    }
}

impl Training {
    /// Header-gated PDF upload. Artifacts commits its reservation and
    /// publication outside the owner transaction; its Create callback runs
    /// again before publication. Linking provenance then reauthorizes under
    /// the company lock. A failed link leaves a tracked artifact for expiry
    /// and recovery; never perform untracked filesystem cleanup.
    pub async fn attach(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        fact_id: i64,
        bytes: &[u8],
    ) -> Result<Evidence> {
        {
            let client = db.get().await.map_err(Error::from)?;
            self.authorize(&**client, scope, company_id, EVIDENCE_MANAGE)
                .await?;
            require_fact(&**client, scope, company_id, fact_id).await?;
        }
        if !bytes.starts_with(b"%PDF-") {
            return Err(TrainingError::InvalidPdf);
        }
        let company = OrganisationId::new(company_id)?;
        let document = self
            .artifacts
            .for_owner(scope, company, &self.document_owner())
            .put(
                db,
                Reference {
                    subject: fact_id.to_string(),
                    kind: "evidence".into(),
                },
                bytes,
                "application/pdf",
            )
            .await?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .mutations
            .begin(client, scope.mutation_context("people.training.attach"))
            .await?;
        writable(tx.sql(), scope, company_id).await?;
        let actor = self
            .authorize(tx.sql(), scope, company_id, EVIDENCE_MANAGE)
            .await?;
        require_fact(tx.sql(), scope, company_id, fact_id).await?;
        let tenant = scope.tenant();
        let saved = tx.mutate(move |sql| Box::pin(async move {
            let row = sql.query_one(&format!("INSERT INTO people_training_evidence (tenant_id, company_id, fact_id, artifact_id, actor_user_id, impersonator_id) VALUES ($1,$2,$3,$4::text::uuid,$5,$6) RETURNING {}", participation::EVIDENCE_COLUMNS), &[&tenant, &company_id, &fact_id, &document.id, &actor.user, &actor.impersonator]).await?;
            let saved = participation::evidence(&row);
            let change = Change { kind: "people_training_evidence".into(), id: saved.id, old: json!({}), new: json!(saved) };
            Ok((saved, vec![change]))
        })).await?;
        tx.commit().await?;
        Ok(saved)
    }

    /// Durable provenance remains listed after Base purges expired bytes.
    pub async fn evidence(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        fact_id: i64,
    ) -> Result<Vec<Evidence>> {
        let client = db.get().await.map_err(Error::from)?;
        self.authorize(&**client, scope, company_id, RECORDS_VIEW)
            .await?;
        if fact_id <= 0 {
            return Err(TrainingError::NotFound);
        }
        Ok(client.query(&format!("SELECT {} FROM people_training_evidence WHERE tenant_id=$1 AND company_id=$2 AND fact_id=$3 ORDER BY id", participation::EVIDENCE_COLUMNS), &[&scope.tenant(), &company_id, &fact_id]).await.map_err(Error::from)?.iter().map(participation::evidence).collect())
    }

    /// Every read re-proves the actor, company, fact and artifact lifecycle.
    pub async fn read_evidence(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        artifact_id: &str,
    ) -> Result<artifacts::Document> {
        {
            let client = db.get().await.map_err(Error::from)?;
            self.authorize(&**client, scope, company_id, RECORDS_VIEW)
                .await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company_id)?,
                &self.document_owner(),
            )
            .read(db, artifact_id)
            .await?)
    }
    pub async fn purge(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<artifacts::Recovery> {
        {
            let client = db.get().await.map_err(Error::from)?;
            self.authorize(&**client, scope, company_id, RETENTION_MANAGE)
                .await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company_id)?,
                &self.document_owner(),
            )
            .purge_expired(db)
            .await?)
    }
    pub async fn purge_holds(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<artifacts::PurgeHold>> {
        let client = db.get().await.map_err(Error::from)?;
        self.authorize(&**client, scope, company_id, RETENTION_MANAGE)
            .await?;
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company_id)?,
                &self.document_owner(),
            )
            .list_purge_holds(client)
            .await?)
    }
    pub async fn retry_purge(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        artifact_id: &str,
    ) -> Result<()> {
        {
            let client = db.get().await.map_err(Error::from)?;
            self.authorize(&**client, scope, company_id, RETENTION_MANAGE)
                .await?;
        }
        Ok(self
            .artifacts
            .for_owner(
                scope,
                OrganisationId::new(company_id)?,
                &self.document_owner(),
            )
            .retry_purge(db, artifact_id)
            .await?)
    }
}
async fn require_fact(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    fact_id: i64,
) -> Result<()> {
    client.query_opt("SELECT id FROM people_training_attendance_facts WHERE tenant_id=$1 AND company_id=$2 AND id=$3", &[&scope.tenant(), &company_id, &fact_id]).await.map_err(Error::from)?.ok_or(TrainingError::NotFound)?;
    Ok(())
}
