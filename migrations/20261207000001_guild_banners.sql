-- Sıralama sayfasının afişi: panelden verilen resim bir kez indirilip 1200x300 JPEG olarak burada saklanır
-- (dış adresin süresi dolsa da afiş kalır, tarayıcı yalnızca panelin kendi adresinden yükler).
CREATE TABLE IF NOT EXISTS guild_banners (
    guild_id   BIGINT      PRIMARY KEY,
    image      BYTEA       NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
