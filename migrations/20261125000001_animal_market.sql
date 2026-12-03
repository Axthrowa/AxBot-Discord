-- Hayvan pazarı: satışa konan hayvan koleksiyondan çıkar, ilan kalkınca ya da satılınca yerine gider.
CREATE TABLE IF NOT EXISTS animal_market (
    id         BIGSERIAL   PRIMARY KEY,
    guild_id   BIGINT      NOT NULL,
    seller_id  BIGINT      NOT NULL,
    animal     TEXT        NOT NULL,
    price      BIGINT      NOT NULL CHECK (price > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS animal_market_guild ON animal_market (guild_id, price);
