-- Üyenin seçtiği saat dilimi (IANA adı, ör. Europe/Istanbul). Etkinlik zamanları buna göre okunur.
CREATE TABLE IF NOT EXISTS user_timezones (
    user_id BIGINT PRIMARY KEY,
    tz TEXT NOT NULL
);
