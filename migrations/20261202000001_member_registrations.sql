-- Üye kayıt sistemi: yetkilinin (ya da üyenin kendisinin) yaptığı her kayıt bir satır.
-- Eski isimler ve yetkili başına kayıt sayıları buradan okunur. Yaş yalnızca burada ve takma adda tutulur.
CREATE TABLE IF NOT EXISTS member_registrations (
    id         BIGSERIAL   PRIMARY KEY,
    guild_id   BIGINT      NOT NULL,
    user_id    BIGINT      NOT NULL,
    -- NULL: üye kendi kendine kaydoldu (ya da yetkili verilerini sildirdi).
    staff_id   BIGINT,
    name       TEXT        NOT NULL,
    age        SMALLINT,
    roles      BIGINT[]    NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    undone_at  TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS member_registrations_user ON member_registrations (guild_id, user_id, id DESC);
CREATE INDEX IF NOT EXISTS member_registrations_staff ON member_registrations (guild_id, staff_id, created_at);
