-- G12: üye referansları ve yetkili mesai kayıtları.
CREATE TABLE IF NOT EXISTS member_vouches (
    guild_id   BIGINT      NOT NULL,
    user_id    BIGINT      NOT NULL,
    author_id  BIGINT      NOT NULL,
    stars      SMALLINT    NOT NULL CHECK (stars BETWEEN 1 AND 5),
    comment    TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, user_id, author_id)
);

CREATE TABLE IF NOT EXISTS staff_shifts (
    id         BIGSERIAL   PRIMARY KEY,
    guild_id   BIGINT      NOT NULL,
    user_id    BIGINT      NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ended_at   TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_staff_shifts_guild ON staff_shifts (guild_id, started_at DESC);
-- Üye başına tek açık mesai.
CREATE UNIQUE INDEX IF NOT EXISTS idx_staff_shifts_open ON staff_shifts (guild_id, user_id) WHERE ended_at IS NULL;
