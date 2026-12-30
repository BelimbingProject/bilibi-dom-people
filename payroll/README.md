# Payroll

Payroll freezes company pay definitions, calculates attested contributions, and finishes each run or submits it for independent approval through Workflow. Companies choose their own country, currencies and contribution rules.

## Set up a period

Resolve `Payroll` through `people/payroll.payroll`. Give each call the signed-in account's sealed `Scope` and the explicit platform company ID.

1. Call `put_settings` with a country identifier and up to twenty uppercase three-letter currency codes. Both settings start empty.
2. Add a classification with `create_classification`, then an item with `create_item`. The item's dates must fit inside its classification.
3. Add a pay window with `create_period`. Windows cannot overlap; the payment date must be on or after the end.
4. Read `sources` and add Leave or Claims mappings with `create_mapping`. Read `attendance_allowances` and use `create_attendance_allowance_mapping` for allowance rule codes.
5. Call `preview_freeze` for the period and currency. Pass the reviewed receipt to `freeze_setup`. A change to the selected contributions invalidates the receipt. Review the returned snapshot's `unmapped_sources`, then call `lock_run`.

**Definitions and mappings are append-only. Locking a run cannot be undone.** Plan bounded dates when a later version will replace a definition: an open-ended version cannot be shortened.

## Malaysia monthly contributions

In **Payroll setup**, save Malaysia (MY or MYS also work) and MYR. Under **EPF, SOCSO and EIS**, select the company’s usual employee group and **Save default**. Choose **Enter contributions manually** to stop applying the tables to new runs. No company is enrolled on upgrade.

Before creating a run, check exceptions for this wage month. Choose an employee and their group where eligibility differs. Choose a pay item and its wage basis for overtime, annual bonus or excluded payments. Choose wage bases separately for each item version. A manual-share mapping follows the company item code across versions. Other earnings count as regular wages. Employee groups stay in force until changed. Check changes in age, residence, prior coverage and exemptions before freezing. Payroll does not infer eligibility from names or employment types. The listed groups cover common cases. Use manual contributions when the required combination is unavailable.

Record LINDUNG 24 Jam participation from PERKESO’s notifications or ASSIST. June 2026 contributions are mandatory. Existing local employees could opt out from 13 July through 31 August 2026. Local employees who did not opt out, first-time local hires after that window, and foreign workers participate. Record an eligible employee’s opt-out using its filed date. When they rejoin, record the paying employer from the rejoin date. Payroll applies the choice to the whole wage month. For workers with multiple employers, record **Another employer pays** when PERKESO confirms a different employer and **This employer pays** when the confirmed payer changes back. Ordinary SOCSO shares still apply at this company. [PERKESO’s scheme rules](https://www.perkeso.gov.my/en/skim-kemalangan-bukan-bencana-kerja-lindung-24-jam) · [PERKESO’s updated FAQ](https://miri.anm.gov.my/images/JANM/AO/Sarawak/Miri/02-Berita/Tahun_2026/20261110/FAQ_LINDUNG24Jam_v_2.3%201.pdf)

Scheduled contributions require a full MYR calendar month within the revision dates and coverage end in the [schedule catalogue](data/schedules.json). Use manual contributions for periods outside that coverage or shorter pay windows. Other currencies use manual contributions automatically. Payroll freezes the reviewed tables, sources, company group and exceptions for the wage month even when payment falls in the next month. Map existing manual contribution items under **Manual share scheme** so intake can detect a duplicate employee or employer share for a scheme the employee’s frozen group covers. PCB is outside this calculation.

You can record **EPF contribution basis** in setup for the first day of the wage month. If eligible wages fall below the frozen monthly minimum and setup has no choice, choose **Monthly minimum** or **Eligible wages** beside the employee totals on the run. The page updates the amounts immediately. Choose eligible wages only when the full monthly minimum does not apply. Use manual contributions for a different applicable minimum that the catalogue does not support. A choice made in setup stays fixed. A choice made on the run stays in the open page until calculation saves it with the schedule. The minimum applies to both EPF shares. SOCSO and EIS use their own wage bases. [EPF Act sections 43(1A) and 52](https://www.kwsp.gov.my/en/others/resource-centre/references/epf-act-1991) · [Minimum Wages Order FAQ](https://www.mohr.gov.my/images/mpgn/FAQ%202024.pdf#page=4)

### Published data and verification

[The schedule catalogue](data/schedules.json) holds the wage bases, employee groups, dates and rates. Each band gives the inclusive ceiling, employer amount and employee amount in sen. Payroll sums rounded earnings for each employee and scheme before looking up a band. A capped table repeats the last band above its ceiling. Percentage rates above a table are in basis points. Employer shares add to employer costs. Only employee shares reduce net pay.

- [KWSP Third Schedule from October 2025](https://www.kwsp.gov.my/documents/d/guest/third_schedule_from_-1-october-2025) supplies Parts A, C, E and F. [KWSP’s examples and wage definition](https://www.kwsp.gov.my/en/employer/responsibilities/mandatory-contribution) include bonuses and exclude overtime and travel allowances. For Part F at all wages and Parts A, C and E above RM20,000, payroll rounds the combined remittance up to a ringgit, rounds the employee percentage to sen and assigns the balance to the employer. When a bonus takes eligible wages from RM5,000 or less to above RM5,000, the employer pays 13% under [Part A](https://www.kwsp.gov.my/documents/d/guest/third_schedule_from_-1-october-2025#page=13) or 6.5% under [Part C](https://www.kwsp.gov.my/documents/d/guest/third_schedule_from_-1-october-2025#page=31) on the full eligible amount. Example 2.4 gives a combined RM269 on RM6,710. The employee pays RM134.20 and the employer funds the remaining RM134.80, including the rounding difference.
- [PERKESO’s wage ceiling](https://www.perkeso.gov.my/en/rate-of-contribution.html) has been RM6,000 since October 2024. [Act 4, both categories](https://www.perkeso.gov.my/images/lindung/lindung-24-jam/NewContributionRateIncludingSKBBK.pdf) lists the employer amount and separate employee columns. The non-employment injury share starts [1 June 2026](https://www.perkeso.gov.my/images/lindung/lindung-24-jam/FAQ_Skim_LINDUNG_24_Jam300526.pdf#page=3). Before then payroll uses only the invalidity share in category I and no employee share in category II.
- [Act 800](https://www.perkeso.gov.my/images/dokumen/151124-Rate%20Contribution%20ACT%20800.pdf) supplies equal EIS shares. Check [eligibility](https://www.perkeso.gov.my/en/our-services/employer-employee/contributions.html) and [insurable wages](https://www.perkeso.gov.my/?Itemid=1280&id=817&option=com_content&view=article). Overtime counts for both PERKESO schemes. Annual bonus and travel reimbursements do not.

On a fresh disposable database, run the mounted walkthrough with the `people-agent` command. Set `BILIBI_PAYROLL_PROOF_OUT` to a private directory and have `pdftotext` on PATH to verify the rendered December payslip. [The scenarios](../fixtures/walkthrough/src/payroll_statutory.rs) check KWSP examples 1.1–1.4, 2.1 and 2.4 under Part F, PERKESO rows 1, 22, 37, 38, 54, 55 and 65, both sides of the June change, mixed earnings, net pay, retries and frozen rules.

## Versions and exact amounts

Dates are inclusive. Versions of one classification or item code cannot overlap. A mapping must fit within its item's dates. One source or allowance rule code can map once per currency during any date interval; mappings in different currencies can coexist.

Item amounts use PostgreSQL `numeric(20,6)`. `NewItem.amount` is a `rust_decimal::Decimal`; negative amounts, values at or above `100000000000000`, and nonzero digits past six decimal places are refused before SQL. Returned `Item.amount` and frozen amounts are exact six-place decimal strings. Callers must parse decimal text directly; never pass through floating point.

Attendance mappings use rule codes, so subsequent rule versions keep the mapping. At least one active rule version must overlap the mapping's dates, and every overlapping active version must use the item's currency. Future-effective versions are included in the choices. The allowance value does not become an additional payroll amount.

## Frozen setup

Each period and currency has one run. Its country and currency are stored on the run; `snapshot` contains `period`, `classifications`, `items`, `mappings`, `attendance_mappings`, `employee_rates` and `unmapped_sources`. Scheduled runs also store the reviewed contribution schedule. Version arrays use stable ID order. Only items and mappings in the run currency are frozen. Later settings and versions cannot change that history.

Payroll reads catalogs and request activity through `Leave::list_types`, `Leave::requested_type_ids`, `Claims::claim_types`, `Claims::requested_claim_type_ids` and `Attendance::list_allowance_rules`. It never queries their tables. Unmapped sources include active types plus archived or inactive types with relevant live requests in the period. Active allowance rules effective in the period and run currency are included too. If a later allowance version has another currency, its frozen mapping is omitted and the source reports `reason: "currency mismatch"`.

A Workforce company read must be current before sources can be read or setup frozen. `PayrollError::NotCurrent` retains the freshness cause. The native Workforce currently always returns current data; no remote adapter or simulated stale path is installed.

## Permissions and writes

| Capability | Use |
| --- | --- |
| `people.payroll.view` | Read setup and Leave/Claims choices |
| `people.payroll.manage` | Change settings, add definitions and mappings, freeze and lock |
| `people.payroll.approve` | Independently approve or reject a calculation |
| `people.payroll.approval.manage` | Publish or withdraw a company’s payroll approval rule |
| `people.payroll.attendance-mappings.manage` | Read and add Attendance mappings |

The **Payroll** and Tenant Owner roles hold the four operating permissions, `people.attendance.time.view` and `people.attendance.punches.manage`. Only Tenant Owner also gets approval rule management by default. Staff holds none of these payroll keys, because pay is other people's private record. A person without a payroll key sees no payroll menu, and every payroll page, document and agent operation refuses them.

**To let someone run payroll, give them the Payroll role** on their page under Administration › Users. It works on its own or beside Staff. The person also needs a desk in the company.

Standard upgrades apply both roles through `bilibi-web seed-production`. After updating, someone must be given the Payroll role on their page under Administration › Users. A Tenant Owner can give it, because giving a role takes role administration and every permission the role holds. Upgrades never change a custom role or a permission given directly to a person, so a custom role copied from an earlier Staff role keeps payroll until an administrator removes it. A tenant that already has its own role named "Payroll" or coded `payroll` keeps that role; the upgrade reports that it skipped the built-in one.

Every call checks current company reach through Workforce's authorization helpers. Impersonated sessions and archived companies are refused. Every write rechecks inside its `MutationBoundary`, holds the writable Company lock and a private company advisory transaction lock, and captures each affected row. PostgreSQL additionally refuses definition updates/deletes, deleting any run, changing a draft except its initial lock, and every change to a locked run. Composite foreign keys retain tenant/company ownership.

Permanent locking and Workflow decisions require 2FA when Platform policy calls for it.

`PayrollError` carries the source page's refusal sentences. `Invalid` holds field errors; pages should show these outcomes without returning fatal transport errors.

## Employee rates

A pay item carries one rate for every employee; a per-employee rate overrides it. Add one with `create_employee_rate` (agent: `people.payroll.employee_rate.create`) for an employment id, a pay item, an exact six-place rate and an effective range. Ranges for one employee and item cannot overlap, and the employee must be working in the company.

A run freezes the rate versions effective in its period. Calculation prices each contribution at the employee's rate in force on that contribution's date, falling back to the item's rate when none applies. A later version supersedes an open-ended earlier one: creating it closes the earlier version the day before it starts. Any other overlap is refused. Later versions never rewrite a frozen run: its snapshot, lines and digest stay as they were. Read the history with `employee_rates` or `people.payroll.employee_rate.list`; the Payroll setup page lists it under Employee pay rates.

## Pay for hours or days

In **Payroll runs**, select an uncalculated run and open **Pay from attendance or shifts**. Choose up to 100 employees, an explicit pay basis and a pay item from the run. Choose any frozen version of its code. Payroll uses the version that covers each work date and refuses the batch if a date has no matching version. The import uses the run's whole period and each employee's eligible dates, including final pay after they leave. Each selected employee must have at least one eligible day.

**Pay for** sets the default for the period. To mix sources, select dates under **Use punches instead** or **Use published shifts instead**. The list compares both durations for each employee and date with an alternative. A selection replaces the default for that day or adds the day if the default has no entry. Other dates use only the default. Select **Review pay** to check who, which sources, the pay item, the quantity and the total before choosing **Add permanently**.

- **Clocked hours** and **Clocked days** use complete attendance days. A day that cannot be paid names the employee and date and, with `people.attendance.punches.manage`, links to [that day's punches](../attendance/README.md#correcting-punches). The link back reopens the run with the same choices.
- **Published shifts by hour** and **Published shifts by day** use shift entries from the published roster. Publish any outstanding roster changes before reviewing pay. Resolve overlapping shifts before importing by hour.
- Daily pay counts one unit per local day. Hourly pay multiplies the rate by the [payable whole minutes](../attendance/README.md#time-for-payroll), divides by 60 and rounds once per day to currency precision. The page shows hours and minutes. Stored contribution units keep decimal hours to six places. Employee rates override the item rate on the dates they cover. Hours use the regular rate throughout.

Importing time from the run page or through `people.payroll.run.add_time` requires Payroll view and manage plus `people.attendance.time.view`. Payroll checks the import again under the company lock before adding earnings. If the review becomes stale, review the new amount before committing.

A fresh review skips matching days. Changing the source, basis, pay item, run, hourly duration or recorded shift spans for an employee and date already imported refuses the batch. A shift cannot overlap punches selected for another date in the same import. New earnings also refuse overlap with full shift spans saved by earlier imports for the employee, including across runs and time sources. Older earnings without recorded spans still use the employee and date duplicate check.

Saved earning evidence identifies the source kind and basis. The contribution records the paid date and, for hourly earnings, `hourly_minutes` for calculation and display. The AI Connect preview shows the run ID, pay item, basis, currency, total and per-day lines with the chosen `source` (`clock` or `roster`), minutes, rate, amount and the same evidence as the saved earning. Source record IDs stay inside the review check. See the [operation guide](guide.md#3-record-contributions) for the optional `alternate_days` input.

## Accept contributions and calculate

Give `intake` a `NewContribution` with an employment ID, frozen item ID, company-unique `source_key`, evidence reference, date, exact units and direction. Payroll reserves references of the form `time:<employee ID>:<YYYY-MM-DD>` for time imports across the company. Parse units from decimal text into `rust_decimal::Decimal`. Units must be greater than zero, below `100000000000000`, and have at most six nonzero fractional places. Directions are `earning`, `deduction` and `employer`. Evidence is a nonblank reference of up to 500 characters; Payroll does not verify the underlying source or infer eligibility.

New contributions require [eligible employment](../workforce/README.md#reading-on-a-callers-connection) on the contribution date. That date must also fall within both the frozen period and item version. Contributions can arrive before or after locking, until calculation. Repeating an accepted key and facts returns the original row even if employment eligibility has since changed. Different facts or another run under that key return `ReplayConflict`. Replays after calculation are refused, matching Bilimbi.

`intake_mapped` selects an item from the frozen Leave or Claims mapping using its source kind, source key and date. The contribution keeps its own replay key. `intake_attendance_allowance` selects a frozen allowance mapping by rule code and always records an earning at the mapped pay-item rate. An empty direction means earning; another direction returns `DirectionConflict`. The mapped browser and AI Connect forms take the source mapping selector. Only the direct intake form takes an item ID. The mapped facade calls replace any item ID on `NewContribution` with the frozen mapping.

After `lock_run`, call `calculate`. At least one contribution is required. Calculation uses accepted contributions and the frozen setup, including when employment records have changed since intake. All result entries and the calculation commit together, and contributions and result entries then close permanently. The same call finishes or submits the calculation according to the [company's approval rule](#finish-a-run).

Each line is rounded once, half away from zero, to the run currency's decimals from Core's currency list (ADR 48), and employee totals add the rounded lines, so a payslip and a ledger posting of it agree. A rate of `12.3456` for `7.5` units pays `92.59` in a two-decimal currency, and forty such lines total `3703.60`. Pay rates keep six decimals: a rate is not an amount. Employer contributions are reported separately; net is earnings minus deductions. A currency code Core does not know refuses items, runs and calculation (`UnknownCurrency`). Intake refuses a product that cannot fit `rust_decimal` at twelve places. Calculation and approval also refuse overflowing totals. Nothing passes through floating point.

`Calculation.snapshot` contains `setup`, source-key-sorted `contributions`, and `result`. The result contains `version: 2`, source-key-sorted input lines followed by any statutory shares in employee and scheme order, and employee-ID-sorted `totals`. Each input line retains the accepted contribution and adds `item_code`, `rate` and `amount`. Statutory lines carry the employee, scheme, wage basis, direction and amount. Totals contain `employee_id`, `earning`, `deduction`, `employer` and `net`. The digest is lowercase SHA-256 over compact JSON with recursively sorted object keys and preserved array order. Later live settings never enter the calculation. Run reads and audit entries for runs and calculations expose only the schedule title, revision date and sources from the frozen schedule. In Payroll setup, viewing the live election and employee choices requires `people.payroll.manage`. Replay always uses the complete stored snapshot. Retrying a pending or decided run returns the stored calculation without another audit mutation.

A `version: 1` result was calculated before lines were rounded and holds twelve-place amounts. It is never recalculated: its lines, totals, digest, approval event and printed documents stay as they were. A run frozen but not yet calculated calculates as version 2.

`run_output` returns the run, contributions, calculation, decision, persisted `entries` and document records from one consistent read snapshot. Exact numeric fields are strings.

## Finish a run

For a new run with no active approval rule, **Finish run** calculates pay and records `finished` with the signed-in operator's name and account. [Reports and payslips](#generate-and-download-documents) are available immediately.

To require review, open **Approval rules** in Workflow, choose the company and **Payroll run**, then publish a rule. **Send for approval** calculates pay and opens a Workflow request. The reviewer follows **Waiting for approval** on the run to see the pay period and total net pay in the run currency. Workflow keeps pay amounts out of notification labels and routing data. Reviewers need payroll view and approval permissions. Nobody who created, locked, calculated or contributed to the run may decide it. Rejection needs a reason. Approval reasons follow the rule. Both decisions are final.

Turning off **Require approval for new requests** affects future submissions. A waiting request keeps its rule, even on retry. A recalled request can be submitted again with a new revision. The Workflow migration installs a one-step rule requiring a reason for companies with an approved run and keeps historical decisions readable. Legacy calculations without a decision or Workflow request retain independent review. Their first submission requires an active payroll approval rule and reuses the stored amounts. If Payroll asks for a rule, enable it in Workflow before submitting.

## Proposed correction path

The following changes are a design for a later release. Current runs and decisions remain permanent.

- **Before calculation** offer Remove on a pay line with Undo. Under the company and run locks, record a cancellation that references the original line. Keep its evidence and audit history. Exclude cancelled lines from payment, release their time reservations and invalidate any open review. Recheck duplicate time and source keys on undo. Allow date corrections to an unused period under the same lock, with the existing overlap and pay-date checks.
- **After rejection or recall** offer Correct run on the existing run page. Start one linked replacement for that period and currency, copying the setup and active lines with their source references. Keep the rejected version and reason visible. Prevent concurrent replacements with a unique predecessor and one open revision per period and currency. Treat copied time as the same reservation. Reprice the corrected version and submit a fresh Workflow round under the current rule. Never carry forward approval.
- **After approval or direct completion** preserve the original calculation, documents and settlement. Show the difference per employee before confirming a correction. Publish only the signed component differences in a separate, versioned adjustment event keyed to the original and replacement. The Finance subscriber must apply each adjustment once, including credits, and reconcile it to the original posting. Do not enable this action until the subscriber can handle reversals and already paid amounts. Never publish the full pay twice.
- **Upgrade and proof** migrate existing runs to first revisions without changing their IDs, digests or event keys. Prove simultaneous corrections, stale previews, restored time conflicts, independent review, audit rollback and duplicate event delivery on the mounted application.

## Approval event: version 1

Payroll declares `people/payroll.run_approved` with `EventType { version: 1 }`. Direct completion and final Workflow approval each store this event once in the transaction that finishes the run. Rejection emits no event. Other Domains read this contract through Base Events; they never read People's tables or call Payroll directly.

The subject is `run:<run_id>` and the tenant-unique publisher key is `run_approved:<run_id>`. The payload is:

```json
{
  "company_id": 1,
  "run_id": 42,
  "reference": "period-reference",
  "currency": "XAA",
  "pay_on": "2026-10-31",
  "components": [
    {"code": "pay-item-code", "direction": "earning", "amount": "15.241566651426"}
  ]
}
```

IDs are JSON integers. `reference` is the frozen period code, `currency` is the run currency, and `pay_on` is the frozen inclusive ISO payment date. Each component aggregates all frozen result lines for one item code and direction, including zero amounts. Scheduled runs use `statutory:<scheme>` for generated shares. Company item codes never change. New pay items cannot use the generated identities `statutory:EPF`, `statutory:SOCSO` or `statutory:EIS`. A legacy item with one of these exact codes keeps its identity and can still be settled in manual runs. It prevents scheduled freeze even if the item version has expired. Other company codes, including `statutory:travel`, work in either mode. Components sort by code then direction; amounts are exact nonnegative decimal strings with twelve places (sums of rounded lines for a version 2 result). The event contains no employee names, identities, contribution evidence or approval reason. Consumers map `currency` and `pay_on` to their own accounting terms.

Base Events limits payloads to 64 KiB and arrays to 100 entries. Payroll returns `ApprovalTooLarge` if the aggregated components exceed either limit, or `DecimalRange` if a component sum exceeds the exact range. Payroll checks these limits when accepting new contributions, reviewing a finish and calculating for completion or submission. Generated shares count toward the limits. A failure to build or record the event, or to write the audit, rolls back the decision.

## Generate and download documents

A finished or approved run can produce a report for all employees or a payslip for one employee in its frozen totals:

```rust,ignore
let report = payroll.generate_document(&scope, company_id, run_id, "report", None).await?;
let payslip = payroll.generate_document(&scope, company_id, run_id, "payslip", Some(employee_id)).await?;
let document = payroll.read_document(&scope, company_id, &report.artifact_id).await?;
```

Generation requires both `people.payroll.manage` and `people.payroll.view`. Reads require `people.payroll.view`. Pass `None` for the report's employee and select an employment ID from the frozen calculation for a payslip. On the run page, use **Generate report PDF** for the full run or the payslip action on an employee total. Current employment changes do not rewrite payroll history.

`DocumentOwner` implements Base Artifacts `Owner` and `PdfOwner`. Its stable owner ID is `people/payroll`; its concrete Rust type name is persisted too. **Do not rename this adapter without a data migration.** The renderer re-reads the finalized calculation, taking only the employee selection from its input. New calculations capture the company name and each employee's name and number in the signed-off snapshot. The PDF uses these names, the frozen period and pay date, currency, pay item names and employee totals. Hourly lines show minutes divided by 60. Calculations without historical names retain their original layout, including the digest. The shared PDF renderer supports printable ASCII and Latin-1 body text. Statutory lines show the scheme, wage basis, direction and amount. Base Artifacts supplies the compact A4 pagination and deterministic PDF serializer. Repeated generation creates separate artifact and provenance IDs with identical PDF bytes.

Base Artifacts must have an effective private storage folder and retention period. An explicitly cleared `artifacts.storage_root` (empty string) or `artifacts.retention_days` (`null`) refuses generation. Configure them through Global settings; Payroll adds no storage setting of its own. Other Base limits, including maximum document size, also apply.

Download through `/people/payroll/documents/{artifact_id}?company_id={company_id}`. The `DOWNLOADS` contribution checks the current view grant on every request. Payroll and Artifacts check the account, company and run's final outcome before releasing bytes. The owner returns 404 for missing or inaccessible documents; the host handles session and route access first. `FileBody` supplies the attachment filename, `private, no-store`, `nosniff` and restrictive content policy.

On the run page and in AI Connect, `people.payroll.report.generate` and `people.payroll.payslip.generate` reserve the PDF during preparation. Artifacts commits reservations and publication before Payroll links the immutable document record through `MutationBoundary`, under the writable company lock. If that link fails, the artifact stays tracked for expiry and recovery. Never remove bytes directly after a failed link: publication might already have committed.

## Purge expired bytes

Use `purge` with `people.payroll.manage` to process Base Artifacts' bounded batch for this company and owner. Unexpired files stay available. Failed cleanup retains its tombstone and records the attempt; Base settings control retry delay, batch size and the attempt limit.

`purge_holds` lists cleanup failures that reached that limit. After fixing storage, call `retry_purge` with the held artifact ID. It releases the cleanup hold and attempts removal again. Every callback checks current company reach, the manage grant and the run's final outcome. These cleanup holds are Base Artifacts' operator worklist, separate from legal holds. No new worker or schedule is installed.

Document provenance and audit evidence remain after the bytes expire or are purged. A listed download can therefore be unavailable; callers should handle that outcome.

## Agent operations

AI Connect keeps the reviewed revision for `people.payroll.run.create`, `people.payroll.run.freeze`, `people.payroll.run.add_time` and `people.payroll.run.calculate`. For a text review, send the unchanged operations with the plan’s `request_key`. A card saves the entries it checked. Review again if the contribution schedule, time, pay, approval rule or submission revision changes.

AI Connect uses the same calculation operation as the payroll pages. On a locked run ready to finish or submit, the `people.payroll.run.calculate` preview shows total net pay as `net` in the run currency and tells you whether the run requires approval. See the [AI Connect payroll guide](guide.md) for the Workflow operations.

## What AI Connect reads

Each read answers what its page shows, with the same checks. The shared rules are in [Workforce](../workforce/README.md#ai-connect-reads-of-the-people-pages).

| Page | Read | Permission |
| --- | --- | --- |
| Payroll setup | `people.payroll.setup.get` | `people.payroll.view` |
| Payroll setup, employee rates | `people.payroll.employee_rate.list` | `people.payroll.view` |
| Payroll runs | `people.payroll.run.list` | `people.payroll.view` |
| One run: people, amounts, totals, decision, documents | `people.payroll.run.get` | `people.payroll.view` |
| Attendance allowances to pay items | `people.payroll.attendance_mapping.list` | `people.payroll.attendance-mappings.manage` |

Nobody reads payroll without one of these two permissions.

## Calculation walkthrough

`fixtures/walkthrough` holds the disposable-database Payroll proof. Run its default binary first, then `cargo run -p bilibi-people-walkthrough --bin payroll`. Then run `cargo run -p bilibi-people-walkthrough --bin payroll_calculation`. The proofs create records through public facades and check exact values, canonical digest, concurrent retries, reviewer exclusions, event publication, grant revocation and PostgreSQL guards. Use only a disposable database.

## Setup pages

Open `/people/payroll/setup` to choose a company, set its country and currencies, and add classification versions, pay items, periods and Leave or Claims mappings. The page keeps Bilimbi's labels, refusal messages and append-only version rules. Each list uses the shared FlexTable with column choices and compact rows; these lists have no pagination or sort controls in Bilimbi.

The Attendance mappings link appears only with `people.payroll.attendance-mappings.manage`. Its destination, `/people/payroll/attendance-mappings`, shows current and future allowance rules, today's mapped items, the add form and mapping history.

Freeze setup shows the period, currency and selected contribution rules in the confirmation. Lock permanently asks separately before locking a run. Both selections stay on the server, clear when the company changes, and are checked against your current grant when you confirm. If permanent locking asks for 2FA, the selection stays ready to retry. A read-only viewer sees the setup and Bilimbi's withheld-control sentence. Every write event checks its grant again, then calls the shared payroll operation, which checks inside its transaction.

Company choices use Workforce's `authorization::company_choices`: active companies plus the already-selected pending or suspended company when still authorized; archived companies are never offered. Core supplies the lifecycle status through Workforce's summary; the pages never query Core's company table. Existing read and write rules still apply to the selected company's records.

For the page proof, run `cargo run -p bilibi-people-walkthrough --bin payroll_pages` against a fresh disposable database. It installs the Platform fixture and exercises the mounted page services with real database writes: each add form, exact decimals, field errors, both source mappings, a future attendance rule, overlap refusals, freeze cancellation and forged parameters, company switching, revoked permission before locking, and a read-only viewer. The resulting accounts can then be used for browser checks.

For PY3, run the default walkthrough on a fresh database, then `BILIBI_PAYROLL_PROOF_OUT=/absolute/private/task-directory cargo run -p bilibi-people-walkthrough --bin payroll_documents`. It creates its own approved run and proves pagination inputs, deterministic reports, payslip selection, policy refusals, download headers, grant revocation, expiry and held cleanup recovery. The output directory receives PDFs and frozen calculation data for comparison with Bilimbi.

**History** in the title row lists the changes to setup, or to attendance mappings, for whoever may manage them. Setup records are only added, each from a date, so an addition counts as a change.

## Runs page

Open `/people/payroll/runs`, choose a company, then choose a frozen run. The Runs menu is under People → Payroll. The page shows the frozen period, country, currency and lock state. Create new runs in Payroll setup.

Before calculation, payroll operators can accept direct pay items, Leave or Claims mappings, and Attendance allowances through three separate forms. Choose an employee by name or number and enter a unique pay line reference, date, units and source document. Direct items come from the selected run's frozen setup. Attendance always earns at its mapped rate.

Locking the setup and calculating pay each require confirmation. Before finishing or sending for approval, review the total net pay in the run currency and any scheduled employee and employer shares. The server keeps the selected run and binds confirmation to the reviewed calculation and rule. If either changes, review the run again.

Pay lines show their rates and amounts before locking or finishing. The page uses the same frozen rates, currency rounding and statutory rules as the final calculation. The warning lists anyone eligible for work during the period with no positive earnings, including an employee with only deductions. It does not prevent a partial run. An unanswered EPF choice withholds that employee's deductions, employer contribution and net pay, and the overall net pay. The run can finish once all choices have answers. The run page offers [report and payslip generation](#generate-and-download-documents) through the same operations as AI Connect. Read-only access keeps the results and downloads visible and explains who can accept contributions and calculate.

The Runs page proof is the `payroll-runs` binary in `fixtures/walkthrough`. On a fresh disposable database, set `BILIBI_PAYROLL_RUN_PROOF_OUT` to a private temporary directory and run `cargo run -p bilibi-people-walkthrough --bin payroll-runs`. It installs the Platform fixture, then exercises manual and mapped intake, time imports, hourly rounding, overlap and replay refusals, final pay, revoked permissions, direct completion, withdrawal during review and rejection, and report/payslip downloads. The `people-agent` walkthrough checks unchanged saves and changes to time, net pay and contribution elections between preview and commit.

With a run open, **History** in the title row lists that run's pay entries, calculations, decisions and documents. The list of runs has none.
