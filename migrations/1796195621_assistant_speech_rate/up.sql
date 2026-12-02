-- Each assistant owns the rate used by browser and server speaker speech.
ALTER TABLE assistants ADD COLUMN speech_rate REAL NOT NULL DEFAULT 1.0 CHECK (speech_rate >= 0.5 AND speech_rate <= 2.0);
