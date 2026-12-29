//! Bilimbi Payroll.Web.DocumentController; FileBody owns private delivery headers.
use crate::Payroll;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use std::sync::Arc;

pub(crate) const SERVICE: &str = "people/payroll.downloads";
pub(crate) struct DocumentDownload {
    pub payroll: Arc<Payroll>,
}
impl Download<Scope, Error> for DocumentDownload {
    fn serve<'a>(&'a self, request: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            if request.operation != "document" {
                return Err(Error::NotFound);
            }
            let company = request
                .query
                .get("company_id")
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let id = request.path.get("id").ok_or(Error::NotFound)?;
            let document = self
                .payroll
                .read_document(request.db, request.scope, company, id)
                .await
                .map_err(|_| Error::NotFound)?;
            let mut filename = format!("payroll-{}.pdf", document.metadata.id);
            if document.metadata.reference.kind == "payslip" {
                let c = request.db.get().await?;
                if let Some(row) = c
                    .query_opt(
                        "SELECT c.snapshot #>> '{setup,period,ends_on}',
                            c.snapshot->'employees'->(d.employee_id::text)->>1
                       FROM people_payroll_documents d
                       JOIN people_payroll_calculations c USING (tenant_id,company_id,run_id)
                      WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.artifact_id=$3::text::uuid
                        AND d.kind='payslip'",
                        &[&request.scope.tenant(), &company, &id],
                    )
                    .await?
                {
                    if let (Some(end), Some(number)) = (
                        row.get::<_, Option<String>>(0),
                        row.get::<_, Option<String>>(1),
                    ) {
                        filename = format!("payslip-{end}-{number}.pdf");
                    }
                }
            }
            Ok(FileBody::attachment(
                document.bytes,
                "application/pdf",
                &filename,
            ))
        })
    }
}
