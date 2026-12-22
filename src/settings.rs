//! Eklenti ayarları deposu: sunucu + eklenti başına bir JSON kaydı (`plugin_settings` tablosu).
//!
//! Ayarlar mesaj başına okunabildiği için bellekte tutulur; PostgreSQL'e yalnızca ilk okumada ve
//! ayar değişince gidilir. Depo klonlanabilir: bot ve web paneli aynı önbelleği paylaşır, panelden
//! kaydedilen ayar bota anında yansır.

use std::any::{Any, TypeId};
use std::sync::Arc;

use dashmap::DashMap;
use poise::serenity_prelude::GuildId;
use serde::de::DeserializeOwned;
use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::Mutex;
use tracing::warn;

use crate::db::snowflake;

/// Bir eklentinin ayar türü. Alanlar `#[serde(default)]` olmalı ki sonradan eklenen ayarlar
/// eski kayıtları bozmasın.
pub trait PluginConfig: Serialize + DeserializeOwned + Default + Send + Sync + 'static {
    /// Tablodaki `plugin` değeri; değiştirilirse eski kayıtlar okunmaz.
    const KEY: &'static str;
}

type Cached = Arc<dyn Any + Send + Sync>;

#[derive(Clone, Default)]
pub struct PluginSettings {
    cache: Arc<DashMap<(GuildId, TypeId), Cached>>,
    /// Sunucu başına yazma sırası.
    locks: Arc<DashMap<GuildId, Arc<Mutex<()>>>>,
}

impl PluginSettings {
    pub async fn get<T: PluginConfig>(&self, db: &PgPool, guild_id: GuildId) -> anyhow::Result<Arc<T>> {
        let key = (guild_id, TypeId::of::<T>());
        // Kilit `await`'ten önce bırakılır.
        let cached = self.cache.get(&key).map(|entry| Arc::clone(entry.value()));
        if let Some(Ok(found)) = cached.map(Arc::downcast::<T>) {
            return Ok(found);
        }

        let raw: Option<String> = sqlx::query_scalar("SELECT data FROM plugin_settings WHERE guild_id = $1 AND plugin = $2")
            .bind(snowflake(guild_id.get())?)
            .bind(T::KEY)
            .fetch_optional(db)
            .await?;
        let value = raw.map_or_else(T::default, |raw| {
            serde_json::from_str(&raw).unwrap_or_else(|e| {
                warn!(guild = %guild_id, plugin = T::KEY, error = %e, "Eklenti ayarı okunamadı, varsayılan kullanılıyor");
                T::default()
            })
        });
        // Okuma sürerken yeni ayar kaydedildiyse o geçerlidir; eskisi üstüne yazılmaz.
        let current = Arc::clone(self.cache.entry(key).or_insert_with(|| Arc::new(value) as Cached).value());
        current.downcast::<T>().map_err(|_| anyhow::anyhow!("ayar türü uyuşmuyor: {}", T::KEY))
    }

    /// Ayarı okuyup `change` ile değiştirir ve kaydeder (değişmediyse yazmaz). Aynı anda gelen değişiklikler sıraya girer:
    /// `get` + `set` ile ikisi de eski hâli okur, biri kaybolurdu.
    pub async fn update<T: PluginConfig + Clone + PartialEq, R>(&self, db: &PgPool, guild_id: GuildId, change: impl FnOnce(&mut T) -> R) -> anyhow::Result<R> {
        match self.try_update(db, guild_id, |value: &mut T| Ok::<R, std::convert::Infallible>(change(value))).await? {
            Ok(result) => Ok(result),
            Err(never) => match never {},
        }
    }

    /// `update` gibi; `change` hata dönerse hiçbir şey yazılmaz.
    pub async fn try_update<T: PluginConfig + Clone + PartialEq, R, E>(
        &self,
        db: &PgPool,
        guild_id: GuildId,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> anyhow::Result<Result<R, E>> {
        let lock = self.lock(guild_id);
        let _guard = lock.lock().await;
        let before = self.get::<T>(db, guild_id).await?;
        let mut value = (*before).clone();
        let result = change(&mut value);
        if result.is_ok() && value != *before {
            self.write(db, guild_id, value).await?;
        }
        Ok(result)
    }

    fn lock(&self, guild_id: GuildId) -> Arc<Mutex<()>> {
        Arc::clone(self.locks.entry(guild_id).or_default().value())
    }

    pub async fn set<T: PluginConfig>(&self, db: &PgPool, guild_id: GuildId, value: T) -> anyhow::Result<()> {
        let lock = self.lock(guild_id);
        let _guard = lock.lock().await;
        self.write(db, guild_id, value).await
    }

    async fn write<T: PluginConfig>(&self, db: &PgPool, guild_id: GuildId, value: T) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO plugin_settings (guild_id, plugin, data) VALUES ($1, $2, $3)
             ON CONFLICT (guild_id, plugin) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
        )
        .bind(snowflake(guild_id.get())?)
        .bind(T::KEY)
        .bind(serde_json::to_string(&value)?)
        .execute(db)
        .await?;
        self.cache.insert((guild_id, TypeId::of::<T>()), Arc::new(value) as Cached);
        Ok(())
    }

    /// Sunucu verisi silindiğinde bellekteki ayarları da unutur.
    pub fn forget_guild(&self, guild_id: GuildId) {
        self.cache.retain(|(guild, _), _| *guild != guild_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default, PartialEq, Serialize, serde::Deserialize)]
    struct Votes(Vec<u32>);

    impl PluginConfig for Votes {
        const KEY: &'static str = "test-votes";
    }

    /// `cargo test live_simultaneous_changes -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_simultaneous_changes_are_all_kept() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 4 }).await?;
        let (settings, guild) = (PluginSettings::default(), GuildId::new(9401));
        settings.set(&db, guild, Votes::default()).await?;
        let mut tasks = tokio::task::JoinSet::new();
        for user in 0..20 {
            let (settings, db) = (settings.clone(), db.clone());
            tasks.spawn(async move { settings.update(&db, guild, |v: &mut Votes| v.0.push(user)).await });
        }
        while let Some(done) = tasks.join_next().await {
            done??;
        }
        let refused = settings.try_update(&db, guild, |v: &mut Votes| {
            v.0.clear();
            Err::<(), _>("sınır")
        });
        assert_eq!(refused.await?, Err("sınır"), "reddedilen değişiklik yazılmaz");
        // Bellekteki değil, veritabanındaki hâl.
        let mut saved = PluginSettings::default().get::<Votes>(&db, guild).await?.0.clone();
        saved.sort_unstable();
        sqlx::query("DELETE FROM plugin_settings WHERE guild_id = 9401").execute(&db).await?;
        assert_eq!(saved, (0..20).collect::<Vec<_>>());
        Ok(())
    }
}
