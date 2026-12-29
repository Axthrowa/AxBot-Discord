-- Biletlere ödenen toplam: ikramiye buradan hesaplanır, sonradan değişen bilet fiyatından değil.
-- Boşsa (bu sürümden önce alınmış bilet) çekiliş anındaki fiyat kullanılır.
ALTER TABLE economy_lottery ADD COLUMN IF NOT EXISTS paid BIGINT;
