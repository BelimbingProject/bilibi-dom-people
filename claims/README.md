# Claims

Employees can record expenses without a separate approver. A company can turn on independent review in [Approval rules](#requests-and-decisions). Claims groups approved expenses by currency for hand-off and CSV export.

Module ID: `people/claims`; crate: `bilibi-people-claims`; registry service: `people/claims.claims`. See [Claims list and record](#claims-list-and-record) and [Claim policies](#claim-policies) for the browser routes.

## Ownership

The module owns nine tables, all of them created here: the catalog
(`people_claim_catalog_groups`, `people_claim_catalog_types`), policies
(`people_claim_policy_versions`), requests and their status history
(`people_claim_submissions`, `people_claim_request_events`), assignments
(`people_claim_employee_enrolments`, `people_claim_assignment_types`,
`people_claim_assignment_employees`) and hand-off batches
(`people_claim_handoff_batches`). Call `bilibi_people_claims::Claims`
(registry service `people/claims.claims`) with the sealed `Scope` and an
explicit platform company id; nothing else queries these tables. An
employee is the employment id (`people_workforce_employments.id`), and the
tables that name one carry a foreign key to it with the company, so a claim
or an assignment member is always an employment of the same company. Core
Company validates the company and the Workforce facade decides who is a
working employee. A login actor is never treated as an employee by itself.

## Authorization

Every write authorizes its own capability for the scope's signed-in actor at
the moment it runs, through `bilibi_people_workforce::authorization`; a
system principal cannot reach the facade. Catalog, currency, policy and
assignment writes need `people.claims.manage`; self-service reads need
`people.claims.submit`; `people.claims.approve` guards decisions and private queues; `people.claims.reimburse` guards payments, batch creation and CSV export; `people.claims.approval.manage` configures optional Base Workflow rules for `people.claims.request`; `people.claims.followup.view` and `people.claims.followup.manage` guard follow-up reads and tasks.
Reading another employee's claim approval history requires
`people.claims.approve`. An employee with current submit access can read the
history of claims for their own working employment.
Staff holds `people.claims.submit`. HR holds `people.claims.manage`. People manager reviews direct reports’ claims with `people.claims.approve` and `workflow.approvals.view`. Assign payment and follow-up separately. Tenant Admin and Tenant Owner hold company-wide review, payment, follow-up, setup and approval rule permissions. See the [People upgrade notes](../workforce/README.md#upgrade-notes-for-people-roles) for custom reviewers. No function takes an
actor, employee or company from input except the company id it authorizes
first. Reads of a company's categories, claim types, policies and
assignments are capability-free company configuration, as in Bilimbi, for
any account that can see the company.

Every write runs through `MutationBoundary` and holds the company's writable lock (`bilibi_company::require_writable`, locked), including currency changes. The facade checks the capability again inside that transaction. Archived companies refuse writes (`CompanyArchived`), and the company lock serializes catalog changes. Policy creation reads the allowed currencies after taking the lock. Refusals
are `ClaimsError` variants or `FieldError`s with Bilimbi's changeset words
(`can't be blank`, `has already been taken`, `must not be before the start
date`, `is not an allowed claim currency for this company`, `must have at
most 2 decimal places`, `must be a whole number`, `is too large`, …).

## Currencies and policies

Claim currencies are the company setting `people.claims.currencies`, edited
through `Claims::put_currencies` or Base Settings (editor capability
`people.claims.manage`). The default is empty: a company accepts no policy
or claim until an operator chooses up to twenty codes of three uppercase
letters. The module ships no currency list: a code's decimals come from
Core's (ADR 48), so a policy or claim in a code Core does not know is
refused.

Each claim, approved amount and policy limit takes at most its currency's
decimals — a finer one is refused, never rounded — and is stored with exactly
those (`100` yen, `12.345` dinar). Amounts recorded before keep their digits,
and approving one in full takes it as claimed.

A claim type belongs to one category and declares a receipt rule (`always`,
`above_threshold`, `never`) and who may claim it (`all_employees`,
`assigned_only`). A policy gives one claim type a period, a currency from the
company's list and optional per-claim, calendar-month and calendar-year
limits, each an amount in its currency below twelve integer digits. A threshold
receipt rule needs the policy's receipt threshold; any other rule drops it.
`create_policy` locks the claim type's row and refuses a period that overlaps
another policy of the type (`OverlappingPolicy`); `end_policy` closes an
open-ended policy (`AlreadyEnded` otherwise), not before its start and not
before a live claim incurred under it (`RequestsAfterEnd`).

`open_claim_types` lists the active claim types of active categories with a
policy in effect on a date (default: today in the company's
`localization.timezone`, UTC when unset), each with that policy; with an
employee, an assigned-only type appears only when an assignment in effect on
that date covers both. Deactivating a category or claim type closes it to
new claims without deleting anything.

## Assignments

An assignment is a named, effective-dated group with the claim types it opens and the employees it covers. `set_assignment_members` replaces both lists together under the assignment's lock. Every claim type and employee must belong to the company, with at most 1,000 of each. `assignable_employees` includes all employment statuses through Workforce's `employees_at_any_status` directory, matching Bilimbi. Claim submission still requires a working employee.

## Self-service

`self_service_employee` and `self_open_claim_types` call `Workforce::authorize_self` on every operation. Workforce re-proves the account link and resolves its working employment in this company. An unlinked or relinked account cannot keep reading its former employee's open types through an old scope. Submission and withdrawal call Workforce's `lock_self_employee` inside their mutation transaction.

## Schema

`migrations/001-catalog-policies-requests.sql` creates the catalog, policy,
request and event tables in the shape Bilimbi's two migrations leave them,
and `002-assignments-handoff.sql` the assignment and hand-off tables with
the request's batch reference. Every table carries its tenant and company
with a foreign key to `companies`; a child row's foreign key includes the
company, so a claim type, policy, request or member never crosses companies.
Date columns are bound and read as text. Checks keep the receipt rules,
eligibilities, statuses, currency shape, positive limits, decision and
reimbursement columns consistent; a partial unique index keeps a receipt
reference on at most one live claim of an employee.

## Walkthrough

`fixtures/walkthrough` runs the Claims block after the Workforce one
(`fixtures/walkthrough/src/claims.rs`): the manager sets Company 001's
currencies, adds a category and three claim types with the three receipt
rules and both eligibilities, adds, overlaps and ends policies, assigns the
assigned-only type to Sam Staff, reads what is open to each employee and
account, deactivates and reactivates the catalog, and ends with PostgreSQL
refusing what the facade never attempts. The viewer, the unlinked admin,
staff without the grant and the contractor at another company show the
refusals.

## Requests and decisions

Call `submit_request(scope, company_id, &NewRequest)` for the signed-in employee. The input names the claim type, expense date, amount, currency, description, receipt number and optional duplicate confirmation. It never names an employee or submitter, and refuses impersonation.

With no published rule (the default), **Record claim** asks the employee to confirm the company, type, date and amount before committing an irreversible entry. Confirmation saves the full amount as `approved` for reimbursement, records the submitting account's display name in `decided_by_name` and creates one history entry. See [Events for other Domains](#events-for-other-domains) for what is published. Withdrawal is available only while a claim is submitted.

To require independent review, open **Approval rules** from the Claims list and publish the **Expense claim** rule for the selected company. The link requires `workflow.approvals.view` and `people.claims.approval.manage`. The default draft has one review stage with a reviewer seat for `people.claims.approve`.

With a published rule, **Submit claim** creates a submitted claim and starts a Workflow request. The request keeps its review steps if the rule changes or is turned off. Withdrawal recalls the request in the same transaction. A replacement account must represent the initiating person recorded by Workflow and still hold the working employment under lock. A reviewer uses `people.claims.request.decide` with the stage, seat and versions returned by `people.claims.request.list`. Only the final approval sets the amount. When `approval.final_vote` is true, pass `input.approved_amount` and a reason to approve less than claimed.

If the company switches between direct recording and review while the form is open, the page asks the employee to review the claim again. Agent callers must pass `requires_approval` from `people.claims.my.get` when previewing and committing `people.claims.request.submit`. A changed mode refuses the write.

Migration `people-claims-006-workflow` adds the decision name and Workflow references without changing existing claims or publishing rules. Pending claims without a Workflow request still require an independent reviewer. Migration `people-claims-008-independent-decision` prevents the submitter from deciding a submitted claim in PostgreSQL.

The write holds Company → Employment locks and re-proves the account link under the employment lock. It checks that the claim type and category are active, any assignment covers the expense date, and the date is not in the future in the company's time zone. The policy must cover that expense date. Its currency must match the request and remain in the company's allowed currencies.

Amounts are positive, take at most the currency's decimals and have at most twelve integer digits. Receipt rules are `always`, `never`, or strictly `above_threshold`. Receipt references collapse whitespace and uppercase before comparison. A reference already used by this employee's live claim refuses with `DuplicateReceipt`. A claim of the same type, date, amount and currency refuses with `PossibleDuplicate` until `confirm_duplicate` is true; only a real match records `duplicate_confirmed = true`.

Calendar-month and calendar-year limits count every live claim of that type and currency, across policy versions. An approved amount replaces its claimed amount in the sum. Rejected and withdrawn claims release both receipt references and limit usage. The company and employment locks prevent concurrent requests from passing the same remaining limit.

| Call | Permission | Rule |
| --- | --- | --- |
| `self_requests`, `self_request_events` | `people.claims.submit` | Resolve the linked employee again on every read. |
| `withdraw_request` | `people.claims.submit` | Only the linked employee's submitted claims. |
| `employee_requests`, `request_events`, team `requests` | `people.claims.approve` | Private claims and history within the reviewer’s reach. |
| `approve_request` with `Approval` | `people.claims.approve` | Submitted claims without a Workflow request. An absent amount means full approval. A lower amount needs a reason. |
| `reject_request` with `Rejection` | `people.claims.approve` | Submitted claims without a Workflow request. A reason is required. |
| `reimburse_request` with `Reimbursement` | `people.claims.reimburse` | Approved only; payment reference is optional, at most 100 characters. |
| `requested_claim_type_ids` | Company configuration read | Distinct live types incurred in the inclusive date range, for Payroll. |

An account cannot review a claim it submitted or one belonging to its current employee. The same ownership check applies to payment. Self-payment requires a directly recorded claim, a current working link to that claim's employment and no published approval rule. A direct claim has round zero, a recorded name and the same actor for submission and decision. `Workforce::owns_employee` checks the current account link under the employment lock, including inactive employments. Refusals use `OwnClaim` and `NotDecidable`. Every transition saves one `people_claim_request_events` row, including the decision reason for approval and rejection. A refusal rolls back the request, history, audit and outbox together.

The unified `requests` read accepts an empty status (all) or any request status, an optional employee and an optional request id. Mine resolves the signed-in employee and returns the complete matching history. Team reads require `people.claims.approve`, stay within the reviewer’s reach (direct reports unless company-wide reach is granted), and return at most 500 matching records: submitted claims oldest first, other filters newest first. `request_employees` supplies employees with matching claims within that reach independently of that window (including every employment status when company-wide reach is granted). Rows include employee numbers and names through Workforce and category/type labels through this module's catalog. Employee claim lists sort by newest expense date and then newest id. Returned timestamps are ISO 8601 UTC strings; render them through Base DateTime in a page.

## Hand-off and CSV download

`handoff_waiting` groups approved, unbatched claims by currency. Company-wide reviewers and payers can read these totals and the batch list. `create_handoff_batch` claims every waiting approved request in the chosen currency under the company lock. The stored batch records its creator, time, count and exact approved total. It refuses empty queues with `NothingToHandOff`. A total of more than twelve integer digits is a `total_amount` field error.

`handoff_batches` returns the original count and total to company-wide reviewers. For payers without company-wide review access, it returns the outstanding count and total in those fields. The Claims payment table, `people.claims.handoff.list` and the batch payment preview show the remaining balance. The agent list and preview expose it as `unpaid_count` and `unpaid_total`. Reviewers see the newest 500 batches, including settled batches. Payers without review access see open batches only.

The page confirms the unpaid count and total before marking a batch reimbursed. Agent callers must pass both values from `people.claims.handoff.list` to `people.claims.handoff.reimburse`. For a batch with unpaid claims, the write checks the confirmed count and total under the company lock before recording any payment. `reimburse_batch` needs `people.claims.reimburse` and pays every still-approved claim in one transaction. If any claim requires a different payer, the entire batch is refused before recording any payments. A fully paid batch returns `NothingToReimburse` from the write.

A payer with only `people.claims.reimburse` can find their own expenses that qualify for [self-payment](#requests-and-decisions) in the Claims list and in `own_payments` on `people.claims.handoff.list`. Settled expenses leave the payment queue. The payment operations return a receipt with the claim or batch ID, paid count, total and currency.

Download a batch at **`GET /people/claims/handoff/{company_id}/{id}`**. The `DOWNLOADS` contribution and `Claims::handoff_export` both recheck `people.claims.reimburse`; another company's batch returns not found. The filename is `claim-handoff-{id}.csv`. `FileBody` supplies UTF-8, attachment disposition, `private, no-store`, `nosniff` and the download security policy.

The export re-reads stored claims and their current statuses. A payer can download the full batch before or after settlement. The 17 columns are `batch_id`, `claim_id`, `employee_number`, `employee_name`, `category`, `claim_type_code`, `claim_type_name`, `incurred_on`, `currency`, `claimed_amount`, `approved_amount`, `receipt_number`, `description`, `status`, `approved_at`, `reimbursed_at`, `payment_reference`. It uses CRLF rows and RFC 4180 quoting. Formula prefixes (`=`, `+`, `-`, `@`, tab, carriage return or newline), including formulas after leading whitespace, receive an apostrophe before quoting. CSV timestamps are UTC without a zone suffix, as in Bilimbi.

Migration `people-claims-003-workflow-history` makes history rows and batch records immutable. Once handed off, a claim cannot change its batch, approved amount or currency; a batch holds one company and currency. Reimbursement can still add payment facts.

## Events for other Domains

Recording a claim directly or completing its approval publishes **`people/claims.request_approved` v1**. Payment publishes **`people/claims.request_reimbursed` v1** for each claim paid, including in a batch. Both use Base Events inside the transaction that records the change. A refusal publishes nothing. Repeated decisions refuse by status and create no duplicate event.

Both events have subject `claim:{id}`. Their keys are `claim:{id}:approved` and `claim:{id}:reimbursed`, unique within the publisher and tenant. The envelope carries the tenant and version. The JSON payload shared by both is:

```json
{
  "company_id": 12,
  "claim_id": 34,
  "reference": "CLM-34",
  "currency": "<company currency>",
  "approved_amount": "80.00",
  "approval_date": "2026-10-22",
  "category_code": "<company category code>"
}
```

IDs are JSON integers. `reference` is the stable `CLM-{claim_id}` reference. The approved amount is an exact decimal string, never a floating-point number. `approval_date` is the company calendar day of the stored decision timestamp, using the company's time zone when the approval is recorded. Reimbursement repeats that date even if the company changes time zone. Migration `people-claims-009-approval-date` preserves the UTC date published for earlier approvals so payments still match Finance records. The backfill preserves existing Watchers revisions. The reimbursement event also includes `reimbursed_at` (ISO 8601 UTC string) and `payment_reference` (string or null). Neither payload includes employee names, contacts or receipts. Finance consumes these recorded facts into its own projection without a dependency on the People container.

## Workflow proof

The PC2 block in `fixtures/walkthrough/src/claim_workflow.rs` runs on the same disposable database. It creates its own catalog and policies through the facade, submits and decides claims, groups currencies, checks CSV quoting and formula neutralisation, and verifies exact event payloads and ordered history. The companion `claim_review.rs` exercises direct recording, self-payment, rule publication and withdrawal, and decisions on pending claims created before Workflow. The walkthrough also covers period limits, duplicate receipts, confirmed duplicates, own-claim refusals, batch rollback, grant revocation, account unlinking and relinking to an inactive employee. PostgreSQL refuses changes to the stored history and hand-off records.

The proof uses an approval whose company day differs from its UTC day, then changes the zone before individual and batch payment.

## Claims list and record

Open **People → My work → Claims** at `/people/claims` to submit expenses and follow their decisions. Mine is the default for a working employee; employees without review permission see only their own claims (without the Audience filter). Reviewers can choose Team; reviewers without a linked working employee start there. Employee and status filters stay in the address through `ListState`. Changing a filter clears unfinished decisions.

Mine and Team show employee, type, expense date, claimed and approved amounts, status, receipt, hand-off batch, decision reason and reimbursement in a `FlexTable`. The claim ID opens `/people/claims/{id}` with submit or review access. Open a pending Workflow claim from Team to see **Approve** and **Reject** when you are eligible to vote. The payment-only queue shows plain claim IDs and offers payment on the list. The selected desk supplies the company; a staff account resolves through its Person to the working employment there. Switch desks in the top bar to change workplace. Employees without review permission can open records only for their own working employment.

Choose the expense date to see the claim types assigned on that date, their limits and receipt rules. The selected policy supplies the currency. The date stays available even if no type is open today. AI Connect accepts the same optional `incurred_on` on `people.claims.my.get` for the list of claim types. The submission preview and write both check the expense date. Withdraw asks for confirmation and re-proves the signed-in employee under the employment lock. Approval and rejection ask for confirmation. The approval that completes review can set the approved amount. Mark reimbursed reviews its payment reference. Cancel and Escape leave the record unchanged. The server retains the selected record and action; confirmation input cannot replace them.

The list also offers [payment and hand-off](#hand-off-and-csv-download). Claim submission and the page and agent payment actions require a session without impersonation. Individual and batch payments capture the payer's display name and whether the expense was self-paid. The claim record and agent claim reads show those payment details. Migration `people-claims-007-payment-attribution` leaves those details blank for earlier payments.

The page and agent use the same reviewed contracts: `people.claims.request.submit`, `.withdraw`, `.decide`, `.approve` and `.reject` for earlier pending claims, `.reimburse`, and `people.claims.handoff.create` and `.reimburse`. They invoke the same supplied-transaction writes. The owner rechecks grants, company state, employee ownership and record state under its locks and saves request history, audit and events together. For setup, see [Claim policies](#claim-policies).

The disposable walkthrough commands `claims-page` and `claim-operations` create expenses and change links or grants for browser checks. The task's one-door proof exercises the common list, record and operation contracts with both audiences, including complete owner history beyond 500 claims and reviewer employee choices outside the bounded team window.

**History** in the title row lists what happened to the open claim, for the claimant and for the people who approve or pay it. The list has none, because each claim opens a page with History.

## Claim policies

Open **People → Settings → Claim policies** at `/people/claims/setup` to set up expenses for a company. Choose a company, save its currency codes, then add categories, claim types, assignments and effective-dated policies.

The five lists use `FlexTable` with `ListState` and `ListColumns`, including the currency list. Each table has column selection, ordering and compact rows. Bilimbi's setup page has no sorting, search or pagination, so those controls are absent. Company selection stays in the address and works in a workspace tile.

An assignment opens assigned-only claim types to selected employees. Its row has two shared multi-selects and **Save members**. Empty selections remove all members. The page reads the event's exact keys and bounds both arrays at 1,000 entries. Compact rows show member counts; return to normal row height to edit members or end dates.

**End** on an open policy or assignment reviews its end date in `ConfirmDialog`. Cancel and Escape leave the record unchanged. The server keeps the selected company, record and date; confirmation cannot replace them. The facade refuses an end before the start or, for a policy, before an existing claim's expense date. End dates cannot be changed after saving.

Every write-shaped event rechecks `people.claims.manage` for the selected company. The page and AI Connect use the same operations to change currencies, categories, claim types, assignments, membership and policies. The operations check the grant again under the company lock. Switching company discards unfinished forms and confirmations. Revoked permission clears private setup rows and prevents the next write. Archived companies follow the standard company chooser; the facade refuses writes with `ClaimsError::CompanyArchived`. Form refusals retain entered values, with validation beside the fields and in an error summary. Messages survive table events until dismissed or replaced.

The PC4 walkthrough runs the registered live page against those records: `cargo run -p bilibi-people-walkthrough --bin claim-setup -- proof`. It creates 70 claim types at active Company 001, posts membership arrays after 80 unrelated fields, checks empty and malformed selections, and exercises cancellation, revoked permission, company changes and tampered confirmations. `revoke` and `restore` change the manager's setup permission while the browser stays open. The default walkthrough archives disposable Company 002; `archived` verifies its typed facade refusal and that no category was created. `archive` is available when that company has not yet been archived.

**History** in the title row lists the changes to categories, claim types, policies, assignments, members and currencies.

## Tenant follow-up rules

`people/claims.request_approved` is offered as a Watchers trigger over `people_rule_claims` (`id`, `company_id`, `revision`, `status`, `label`, `approved_amount`, `currency`). `people.claims.request.follow_up` creates a private Core activity on the approved claim, using `record_id`, `expected_revision`, `assignee_user_id` and `title`. It rechecks `people.claims.followup.view` and `people.claims.followup.manage`, the writable company, current revision and approved status under the source locks. These separate follow-up keys grant no approval or reimbursement authority. No rule marks money paid.

Claims operations that update a source row advance its `rule_revision`. `watchers` holds the two Claims follow-up keys, `watchers.run.execute` and `core.activity.system.create` as installed, and event delivery (`domain-events`) is on unless withdrawn. The human approving or re-enabling the watcher must also hold `core.activity.manage` with All reach; this does not grant the principal that permission. Draft and approve a watcher through Base Watchers; select the company with a `company_id` condition when needed. The recipient must be active with a desk in the source company. The task contains only its approved title and a claim reference, with no claim facts or email. Only repeated execution of the same watcher action for one immutable logical event shares a task; different watchers, separate events and manual requests create independent tasks, including requests made after an earlier task is deleted (Platform `apps/core/activity/README.md`, Follow-up operations).

Run the mounted proof on a fresh disposable database with `DATABASE_URL=… ./fixtures/walkthrough/watchers-followup.sh` from this Domain. The companion Platform example drives Base Watchers, Events and Queue, checks one private task per watcher and logical event (including multipart events), independent watchers and manual requests, and retry after the task commits, and refuses stale revisions and a foreign recipient.

## What AI Connect reads

Each read answers what its page shows, with the same checks. The shared rules are in [Workforce](../workforce/README.md#ai-connect-reads-of-the-people-pages).

| Page | Read | Permission |
| --- | --- | --- |
| My claims | `people.claims.my.get` | `people.claims.submit` |
| Claim approvals | `people.claims.request.list` | `people.claims.approve` |
| Payment hand-off | `people.claims.handoff.list` | `people.claims.reimburse` |
| Claim setup | `people.claims.setup.get` | `people.claims.manage` |
