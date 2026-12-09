-- G11 Ekonomi 2.0: ürün türleri, stok, kişi başı sınır, satın alma / kullanma mesajı; çekilişte para ödülü.
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS usable BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS consume BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS auto_use BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS stock INTEGER CHECK (stock >= 0);
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS max_per_user INTEGER CHECK (max_per_user > 0);
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS buy_message TEXT;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS use_message TEXT;
ALTER TABLE giveaways ADD COLUMN IF NOT EXISTS money_prize BIGINT NOT NULL DEFAULT 0 CHECK (money_prize >= 0);
ALTER TABLE giveaways ADD COLUMN IF NOT EXISTS xp_prize BIGINT NOT NULL DEFAULT 0 CHECK (xp_prize >= 0);
-- Ürün etkileri: XP iksiri, asma kilit, ganimet kutusu, para kesesi.
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS effect TEXT;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS effect_value BIGINT NOT NULL DEFAULT 0;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS effect_hours INTEGER NOT NULL DEFAULT 0;
-- Üretim tarifleri: ürün = malzemeler × adet.
CREATE TABLE IF NOT EXISTS shop_recipes (
    guild_id       BIGINT  NOT NULL,
    item_id        BIGINT  NOT NULL REFERENCES shop_items (id) ON DELETE CASCADE,
    ingredient_id  BIGINT  NOT NULL REFERENCES shop_items (id) ON DELETE CASCADE,
    quantity       INTEGER NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (item_id, ingredient_id)
);
CREATE INDEX IF NOT EXISTS shop_recipes_guild_idx ON shop_recipes (guild_id);
-- Prestij, meslek, işletme.
ALTER TABLE economy_accounts ADD COLUMN IF NOT EXISTS prestige INTEGER NOT NULL DEFAULT 0;
ALTER TABLE economy_accounts ADD COLUMN IF NOT EXISTS job TEXT;
ALTER TABLE economy_accounts ADD COLUMN IF NOT EXISTS shifts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE economy_accounts ADD COLUMN IF NOT EXISTS business_level INTEGER NOT NULL DEFAULT 0;
ALTER TABLE economy_accounts ADD COLUMN IF NOT EXISTS business_since TIMESTAMPTZ;
-- Saatlik piyango biletleri.
CREATE TABLE IF NOT EXISTS economy_lottery (
    guild_id  BIGINT  NOT NULL,
    user_id   BIGINT  NOT NULL,
    tickets   INTEGER NOT NULL CHECK (tickets > 0),
    PRIMARY KEY (guild_id, user_id)
);
