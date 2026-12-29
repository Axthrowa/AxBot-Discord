-- Son adet önce 0'a düşürülür, satır ardından silinir (`take_items`, `gift`, `craft`). Eski kural (> 0) bunu
-- engellediği için üye elindeki son ürünü kullanamıyor, hediye edemiyor, üretimde harcayamıyordu.
ALTER TABLE economy_inventory DROP CONSTRAINT IF EXISTS economy_inventory_quantity_check;
ALTER TABLE economy_inventory ADD CONSTRAINT economy_inventory_quantity_check CHECK (quantity >= 0);
