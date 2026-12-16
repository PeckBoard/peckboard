-- Per-speaker equalizer: bass / mid / treble gain in dB (0 = flat).
ALTER TABLE audio_outputs ADD COLUMN eq_bass_db REAL NOT NULL DEFAULT 0 CHECK (eq_bass_db >= -12 AND eq_bass_db <= 12);
ALTER TABLE audio_outputs ADD COLUMN eq_mid_db REAL NOT NULL DEFAULT 0 CHECK (eq_mid_db >= -12 AND eq_mid_db <= 12);
ALTER TABLE audio_outputs ADD COLUMN eq_treble_db REAL NOT NULL DEFAULT 0 CHECK (eq_treble_db >= -12 AND eq_treble_db <= 12);
