-- Last.fm yerine ListenBrainz (ücretsiz, bot anahtarı gerektirmez): üye kendi kullanıcı token'ını verir.
DROP TABLE IF EXISTS lastfm_links;
CREATE TABLE IF NOT EXISTS listenbrainz_links (
    user_id   BIGINT      PRIMARY KEY,
    username  TEXT        NOT NULL,
    token     TEXT        NOT NULL,
    linked_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
