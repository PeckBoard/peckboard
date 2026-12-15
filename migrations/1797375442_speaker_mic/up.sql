-- Speaker microphones and per-assistant wake phrases. Mics start off.
ALTER TABLE audio_outputs ADD COLUMN mic_enabled BOOLEAN NOT NULL DEFAULT 0;
ALTER TABLE audio_outputs ADD COLUMN hub_url TEXT;
ALTER TABLE audio_outputs ADD COLUMN hub_token TEXT;
ALTER TABLE assistants ADD COLUMN wake_phrase TEXT;
