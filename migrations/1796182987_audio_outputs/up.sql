-- Named network speakers. Existing assistants keep NULL, meaning browser playback.
CREATE TABLE IF NOT EXISTS audio_outputs (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('http_wav', 'tcp_pcm')),
    address TEXT NOT NULL,
    sample_rate INTEGER NOT NULL DEFAULT 24000 CHECK (sample_rate IN (16000, 22050, 24000, 44100, 48000)),
    volume REAL NOT NULL DEFAULT 1.0 CHECK (volume >= 0.0 AND volume <= 1.0),
    allow_public_address BOOLEAN NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

ALTER TABLE assistants ADD COLUMN audio_output_id TEXT REFERENCES audio_outputs(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_assistants_audio_output ON assistants(audio_output_id);
