//! Web Panel: ses kayıtları (`/kayıt`): listeleme, indirme, silme.

use std::fmt::Write as _;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use poise::serenity_prelude::{GuildId, UserId};
use serde::Deserialize;

use super::auth;
use super::can_manage;
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use crate::recording;
use crate::web::{escape, WebState};

/// Oturum açık ve sunucuyu yönetebiliyorsa sunucu kimliği.
async fn allowed(state: &WebState, headers: &HeaderMap, guild: u64) -> Result<(auth::Session, GuildId), Box<Response>> {
    let Some(session) = auth::session(state, headers).await else {
        return Err(Box::new(auth::login_required()));
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return Err(Box::new(forbidden()));
    };
    if !can_manage(state, session.user, guild_id).await {
        return Err(Box::new(forbidden()));
    }
    Ok((session, guild_id))
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// `GET /panel/sunucu/{guild}/ses-kayitlari`
pub async fn list_page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    let (session, guild_id) = match allowed(&state, &headers, guild).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    let Some(guild_name) = state.cache.guild(guild_id).map(|g| g.name.clone()) else {
        return forbidden();
    };
    let active = recording::active_id(guild_id);

    // Kayıtlar: (kimlik, [(dosya, boyut)]), en yeni önce.
    let mut sessions: Vec<(String, Vec<(String, u64)>)> = Vec::new();
    if let Ok(mut dirs) = tokio::fs::read_dir(recording::guild_dir(guild_id)).await {
        while let Ok(Some(dir)) = dirs.next_entry().await {
            let Some(id) = dir.file_name().to_str().filter(|n| recording::valid_id(n)).map(str::to_owned) else { continue };
            let mut files = Vec::new();
            if let Ok(mut entries) = tokio::fs::read_dir(dir.path()).await {
                while let Ok(Some(file)) = entries.next_entry().await {
                    let Some(name) = file.file_name().to_str().filter(|n| recording::valid_file(n)).map(str::to_owned) else { continue };
                    let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
                    files.push((name, size));
                }
            }
            files.sort();
            sessions.push((id, files));
        }
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.0.parse::<i64>().unwrap_or(0)));

    let mut body = String::with_capacity(4096);
    body.push_str(
        "<div class=\"card\"><h2>🎙️ Ses kayıtları</h2>\
         <p>Her konuşmacı ayrı dosyadır (Opus, .ogg); ayrıca <b>Herkes (karışık kayıt)</b> karşılıklı konuşmayı tek dosyada verir. \
         Dosyalar aynı anda başlar, bir ses düzenleyicide üst üste koyulabilir. \
         Yalnızca <b>Kayda katıl</b>'a basan üyeler kaydedilir. Kayıtlar 7 gün sonra kendiliğinden silinir.</p></div>",
    );
    if sessions.is_empty() {
        body.push_str("<div class=\"card\" style=\"margin-top:16px;\"><p class=\"note\">Henüz kayıt yok. Ses kanalındayken <code>/kayıt başlat</code> yaz.</p></div>");
    }
    for (id, files) in &sessions {
        let when = id
            .parse::<i64>()
            .ok()
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map_or_else(|| id.clone(), |t| t.with_timezone(&chrono_tz::Europe::Istanbul).format("%d.%m.%Y %H:%M").to_string());
        let recording_now = active.as_deref() == Some(id.as_str());
        let _ = write!(body, "<div class=\"card\" style=\"margin-top:16px;\"><h3>{}{}</h3>", escape(&when), if recording_now { " · 🔴 kaydediliyor" } else { "" });
        if files.is_empty() {
            body.push_str("<p class=\"note\">Bu kayıtta dosya yok.</p>");
        }
        body.push_str("<ul>");
        for (file, size) in files {
            let user = file.trim_end_matches(".ogg").parse::<u64>().ok().filter(|u| *u != 0).map(UserId::new);
            let name = if file == recording::MIX_FILE {
                Some("🎧 Herkes (karışık kayıt)".to_owned())
            } else {
                None
            };
            let name = name
                .or_else(|| user.and_then(|u| state.cache.guild(guild_id).and_then(|g| g.members.get(&u).map(|m| m.display_name().to_owned())))
                .or_else(|| user.and_then(|u| state.cache.user(u).map(|u| u.name.clone()))))
                .unwrap_or_else(|| file.clone());
            if recording_now {
                let _ = write!(body, "<li>{} <span class=\"note\">({})</span></li>", escape(&name), size_text(*size));
            } else {
                let _ = write!(
                    body,
                    "<li><a href=\"/panel/sunucu/{guild}/ses-kaydi/{id}/{file}\" download>{}</a> <span class=\"note\">({})</span></li>",
                    escape(&name),
                    size_text(*size)
                );
            }
        }
        body.push_str("</ul>");
        if !recording_now {
            let _ = write!(
                body,
                "<form method=\"POST\" action=\"/panel/sunucu/{guild}/ses-kaydi/{id}/sil\" onsubmit=\"return confirm('Bu kayıt kalıcı olarak silinsin mi?')\">\
                 <input type=\"hidden\" name=\"csrf\" value=\"{}\"><button class=\"btn sm danger\" type=\"submit\">Kaydı sil</button></form>",
                escape(&session.csrf)
            );
        }
        body.push_str("</div>");
    }

    let title = format!("Ses kayıtları — {guild_name}");
    let nav = GuildNav { id: guild_id, name: &guild_name, active: "ses-kayitlari" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: &title, body }).await).into_response()
}

/// `GET /panel/sunucu/{guild}/ses-kaydi/{id}/{file}`
pub async fn download(State(state): State<WebState>, headers: HeaderMap, Path((guild, id, file)): Path<(u64, String, String)>) -> Response {
    let guild_id = match allowed(&state, &headers, guild).await {
        Ok((_, guild_id)) => guild_id,
        Err(response) => return *response,
    };
    if !recording::valid_id(&id) || !recording::valid_file(&file) || recording::active_id(guild_id).as_deref() == Some(id.as_str()) {
        return forbidden();
    }
    let path = recording::guild_dir(guild_id).join(&id).join(&file);
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "audio/ogg".to_owned()),
                (header::CONTENT_DISPOSITION, format!("attachment; filename=\"kayit-{id}-{file}\"")),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => forbidden(),
    }
}

#[derive(Deserialize)]
pub struct DeleteForm {
    csrf: String,
}

/// `POST /panel/sunucu/{guild}/ses-kaydi/{id}/sil`
pub async fn delete(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((guild, id)): Path<(u64, String)>,
    Form(form): Form<DeleteForm>,
) -> Response {
    let (session, guild_id) = match allowed(&state, &headers, guild).await {
        Ok(ok) => ok,
        Err(response) => return *response,
    };
    if form.csrf != session.csrf || !recording::valid_id(&id) || recording::active_id(guild_id).as_deref() == Some(id.as_str()) {
        return forbidden();
    }
    match tokio::fs::remove_dir_all(recording::guild_dir(guild_id).join(&id)).await {
        Ok(()) => tracing::info!(guild = %guild_id, user = %session.user, id, "Ses kaydı panelden silindi"),
        Err(e) => tracing::warn!(guild = %guild_id, id, error = %e, "Ses kaydı silinemedi"),
    }
    Redirect::to(&format!("/panel/sunucu/{guild}/ses-kayitlari")).into_response()
}
