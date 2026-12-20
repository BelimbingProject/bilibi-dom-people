-- Attendance shift break windows: a break the planner may place anywhere
-- inside a range, instead of a fixed number of minutes.
ALTER TABLE people_attendance_shift_definitions
  ADD COLUMN break_window_start_minute integer,
  ADD COLUMN break_window_end_minute integer;

ALTER TABLE people_attendance_shift_definitions
  ADD CONSTRAINT people_attendance_shift_definitions_break_window_check
  CHECK (
    (break_window_start_minute IS NULL) = (break_window_end_minute IS NULL)
    AND (
      break_window_start_minute IS NULL
      OR (
        break_window_start_minute BETWEEN 0 AND 1439
        AND break_window_end_minute BETWEEN 0 AND 1439
        AND break_window_end_minute <> break_window_start_minute
        AND break_minutes = 0
      )
    )
  );
