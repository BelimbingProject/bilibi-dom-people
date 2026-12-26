-- Migrations 006–008 check direction even for rows with no time fields.
-- On upgrades with deductions or employer amounts they would reject those
-- rows before the corrected checks can run. Keep the real column intact
-- under a temporary name within this one migration transaction. The original
-- direction check follows the rename. The placeholder never holds data.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM people_payroll_contributions WHERE direction <> 'earning') THEN
        ALTER TABLE people_payroll_contributions RENAME COLUMN direction TO original_direction;
        ALTER TABLE people_payroll_contributions ADD COLUMN direction text;
    END IF;
END $$;
