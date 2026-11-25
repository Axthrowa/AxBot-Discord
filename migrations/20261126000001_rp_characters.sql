-- Rol yapma karakterleri: üyenin "önek:metin" mesajları bu ad ve avatarla webhook üzerinden gönderilir.
CREATE TABLE IF NOT EXISTS rp_characters (
    id         BIGSERIAL   PRIMARY KEY,
    user_id    BIGINT      NOT NULL,
    name       TEXT        NOT NULL,
    prefix     TEXT        NOT NULL,
    avatar_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS rp_characters_name ON rp_characters (user_id, lower(name));
