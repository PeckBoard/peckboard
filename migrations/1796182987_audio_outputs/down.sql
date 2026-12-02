DROP INDEX IF EXISTS idx_assistants_audio_output;
ALTER TABLE assistants DROP COLUMN audio_output_id;
DROP TABLE IF EXISTS audio_outputs;
