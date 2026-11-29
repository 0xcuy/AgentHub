-- Backfill outcome classes for rows written while push delivery tracking was
-- introduced, and sanitize any detailed validation errors those rows may still
-- contain. HTTP and already-sanitized transport errors keep their meaning.
UPDATE a2a_tasks
SET push_last_error = 'webhook destination failed validation'
WHERE push_last_error IS NOT NULL
  AND push_last_error NOT LIKE 'webhook returned HTTP %'
  AND push_last_error NOT LIKE 'webhook request failed: %';

UPDATE a2a_tasks
SET push_last_outcome = CASE
    WHEN push_last_error IS NULL THEN 'success'
    WHEN push_last_error LIKE 'webhook returned HTTP %' THEN 'http-error'
    WHEN push_last_error = 'webhook destination failed validation' THEN 'validation-error'
    ELSE 'transport-error'
END
WHERE push_last_outcome IS NULL
  AND push_last_attempt_at IS NOT NULL;
