-- Müzik istatistiği: AxBot'un çaldığı ve dinleyicinin sonuna kadar (yarısı / 4 dk) dinlediği şarkılar.
CREATE TABLE IF NOT EXISTS music_listens (
    id        BIGSERIAL   PRIMARY KEY,
    guild_id  BIGINT      NOT NULL,
    user_id   BIGINT      NOT NULL,
    artist    TEXT,
    title     TEXT        NOT NULL,
    played_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS music_listens_artist ON music_listens (guild_id, lower(artist));
CREATE INDEX IF NOT EXISTS music_listens_user ON music_listens (guild_id, user_id, played_at);

-- Last.fm bağlantısı (scrobble için oturum anahtarı).
CREATE TABLE IF NOT EXISTS lastfm_links (
    user_id     BIGINT      PRIMARY KEY,
    username    TEXT        NOT NULL,
    session_key TEXT        NOT NULL,
    linked_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
