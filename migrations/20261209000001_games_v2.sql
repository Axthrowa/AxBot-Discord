-- G15 2. kısım: evcil hayvan, çiftlik, gacha kartları, istek listesi, klanlar ve kumar istatistiği.
CREATE TABLE IF NOT EXISTS game_pets (
    guild_id    BIGINT      NOT NULL,
    user_id     BIGINT      NOT NULL,
    name        TEXT        NOT NULL,
    kind        TEXT        NOT NULL,
    xp          INT         NOT NULL DEFAULT 0,
    last_fed    TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_played TIMESTAMPTZ NOT NULL DEFAULT now(),
    adopted_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, user_id)
);

CREATE TABLE IF NOT EXISTS game_farm_plots (
    guild_id   BIGINT      NOT NULL,
    user_id    BIGINT      NOT NULL,
    plot       SMALLINT    NOT NULL,
    crop       TEXT        NOT NULL,
    planted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, user_id, plot)
);

CREATE TABLE IF NOT EXISTS game_gacha_cards (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    card     TEXT   NOT NULL,
    count    INT    NOT NULL DEFAULT 1,
    PRIMARY KEY (guild_id, user_id, card)
);

CREATE TABLE IF NOT EXISTS game_gacha_wishlist (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    card     TEXT   NOT NULL,
    PRIMARY KEY (guild_id, user_id, card)
);

CREATE TABLE IF NOT EXISTS game_clans (
    id         BIGSERIAL   PRIMARY KEY,
    guild_id   BIGINT      NOT NULL,
    name       TEXT        NOT NULL,
    owner_id   BIGINT      NOT NULL,
    bank       BIGINT      NOT NULL DEFAULT 0 CHECK (bank >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_game_clans_name ON game_clans (guild_id, lower(name));

CREATE TABLE IF NOT EXISTS game_clan_members (
    guild_id  BIGINT      NOT NULL,
    user_id   BIGINT      NOT NULL,
    clan_id   BIGINT      NOT NULL REFERENCES game_clans (id) ON DELETE CASCADE,
    joined_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (guild_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_game_clan_members_clan ON game_clan_members (clan_id);

CREATE TABLE IF NOT EXISTS economy_gamble_stats (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    game     TEXT   NOT NULL,
    played   INT    NOT NULL DEFAULT 0,
    wins     INT    NOT NULL DEFAULT 0,
    net      BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, user_id, game)
);
