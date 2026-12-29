-- Yetkili gelen kutusunda bekleyen üye bildirimleri ("Yetkiliye bildir") ve otomatik moderasyon yakalamaları.
-- İşlenen kayıt silinir; işlenmeyen yakalama 7, bildirim 90 gün sonra kendiliğinden silinir.
CREATE TABLE inbox_items (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    guild_id    BIGINT      NOT NULL,
    kind        TEXT        NOT NULL,   -- bildirim, yakalama
    user_id     BIGINT      NOT NULL,   -- mesajı yazan
    reporter_id BIGINT,                 -- bildiren (yalnız bildirim)
    channel_id  BIGINT      NOT NULL,
    message_id  BIGINT,                 -- yalnız bildirim (yakalanan mesaj çoğunlukla silinmiştir)
    reason      TEXT        NOT NULL,   -- bildirimin önemi / tetiklenen kural
    content     TEXT        NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX inbox_items_guild ON inbox_items (guild_id, kind, id);
