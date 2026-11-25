-- Web doğrulamada alt hesap ipucu: tarayıcı çerezinin ve IP'nin sunucuya özel, tuzlu özeti (ham değer saklanmaz).
-- 30 günden eski satırlar her yeni doğrulamada silinir.
CREATE TABLE IF NOT EXISTS verify_marks (
    guild_id BIGINT NOT NULL,
    user_id BIGINT NOT NULL,
    kind TEXT NOT NULL,
    hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, user_id, kind, hash)
);
CREATE INDEX IF NOT EXISTS verify_marks_lookup ON verify_marks (guild_id, kind, hash);
