# Payroll runs

Payroll turns a period's pay definitions and attested contributions into a frozen calculation that an independent person approves. Every operation takes `company_id`, and every write is a reviewed plan: read the preview, then commit it.

## 1. Set up the company

1. `people.payroll.settings.replace` with a country identifier and the currency codes this company pays in.
2. `people.payroll.classification.create` for each group of pay items (for example basic pay, allowances, deductions).
3. `people.payroll.item.create` for each pay item: a classification, a currency, a fixed rate and effective dates.
4. `people.payroll.period.create` for each pay window. Periods cannot overlap, and the pay date is on or after the window end.
5. Map Leave, Claims and Attendance sources to pay items with `people.payroll.mapping.create` and `people.payroll.attendance_mapping.create`.

`people.payroll.setup.get` shows all of this in one call, with the ids the next steps need. Definitions are append-only. Add a new version with new effective dates instead of editing an old one.

## 2. Create the run

`people.payroll.run.create` (the same operation as `people.payroll.run.freeze`) freezes one period and one currency. Its plan shows the period and the country it will freeze, and refuses an unknown period, an unconfigured currency or a period that already has a run in that currency. The frozen run keeps the definitions that were effective then, so later setup changes never rewrite it.

Find the runs you already have with `people.payroll.run.list`, and read one with `people.payroll.run.get`. Each shows its period, currency and whether it is locked.

## 2b. Give one employee their own rate

`people.payroll.employee_rate.create` sets one employee's rate for one pay item over an effective range; `people.payroll.employee_rate.list` shows the history. A run uses the employee's rate in force on each contribution's date instead of the item's, so a salary is a rate, not a unit quantity. A later rate closes an open-ended earlier one the day before it starts; other overlaps are refused, and a later rate never changes a run that was already created.

## 3. Record contributions

Use `people.payroll.run.add_time` for up to 100 employees at once. Supply `company_id`, `run_id`, an hourly or daily `item_id` from the run, `employee_ids` from the employee directory and a `basis` of `clock_hours`, `clock_days`, `roster_hours` or `roster_days`. The preview shows new earnings by date, the minutes, rate and total. Commit with the preview's `expected` value. If the time changes, preview it again before committing. Already added days do not pay twice. Choose one time source and pay item for the whole run period. Check missing punches before importing clocked time.

`people.payroll.run.intake` records one earning, deduction or employer contribution for an employment id against a frozen pay item. `people.payroll.run.intake_mapped` picks the item from a frozen Leave or Claims mapping, and `people.payroll.run.intake_attendance` earns at the rate of a frozen Attendance allowance mapping. Use a stable `source_key` per fact: repeating the same key and facts returns the original row. The date must fall inside the period and the item's effective dates, and the employee must have been eligible to work in the company on that date.

## 4. Lock, calculate and approve

1. `people.payroll.run.lock` locks the run's setup. Contribution intake stays open until calculation. Locking cannot be undone.
2. `people.payroll.run.calculate` computes each line exactly. It needs at least one contribution, and a retry returns the same stored calculation.
3. `people.payroll.run.approve` or `people.payroll.run.reject` records the final decision with a reason. The approver must hold the approval permission (the Payroll role gives it) and must not have created, locked, calculated or contributed to the run.

Plans for manual and mapped intake, attendance allowance intake, locking, calculation and approval decisions check that the run exists in the company and show its period, currency and lock state. For time imports, review the proposed earnings in the `add_time` preview described in step 3. Use `people.payroll.run.get` to check the period and lock state.

## 5. Payslips and reports

For an approved run, `people.payroll.payslip.generate` creates one employee's payslip PDF and `people.payroll.report.generate` creates the whole run's report. Both reserve the document in the plan, then link it to the run on commit.

## Statutory contributions

A company's statutory rates and bases are its own data, not code. Payroll currently records them as ordinary deductions or employer contributions through the intake operations; a configurable country-and-policy-driven rule set is not installed yet.
