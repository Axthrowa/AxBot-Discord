-- Panelden yapılan ayar değişiklikleri: yalnızca değişen alanların eski ve yeni değeri
-- ({"ayar anahtarı": {"alan": değer}}). Sunucu başına son 100 kayıt tutulur.
CREATE TABLE settings_history (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    guild_id   BIGINT      NOT NULL,
    user_id    BIGINT,
    page       TEXT        NOT NULL,
    old        JSONB       NOT NULL,
    new        JSONB       NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX settings_history_guild ON settings_history (guild_id, id);
