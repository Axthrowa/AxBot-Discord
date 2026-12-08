-- G11 Ekonomi 2.0: ürün türleri, stok, kişi başı sınır, satın alma / kullanma mesajı; çekilişte para ödülü.
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS usable BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS consume BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS auto_use BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS stock INTEGER CHECK (stock >= 0);
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS max_per_user INTEGER CHECK (max_per_user > 0);
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS buy_message TEXT;
ALTER TABLE shop_items ADD COLUMN IF NOT EXISTS use_message TEXT;
ALTER TABLE giveaways ADD COLUMN IF NOT EXISTS money_prize BIGINT NOT NULL DEFAULT 0 CHECK (money_prize >= 0);
