//! What the Training pages show, as AI Connect reads, one file for each
//! operation contribution they join.
pub(crate) mod catalog;
pub(crate) mod governance;
pub(crate) mod requests;

/// Who stored a row, which no Training page needs to name.
const STAMPS: [&str; 2] = ["actor_user_id", "impersonator_id"];

/// Today where the company is.
async fn today(
    db: &bilibi_database::Db,
    scope: &bilibi_tenancy::Scope,
    company: i64,
) -> bilibi_database::Result<jiff::civil::Date> {
    let company = bilibi_party_ids::OrganisationId::new(company)
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let client = db.get().await?;
    bilibi_datetime::company_today(&**client, scope, Some(company)).await
}
