//! Merkezi gateway event yönlendiricisi. Her event ilgili modüle dağıtılır.

use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Mentionable, Message, RoleId};
use tracing::{debug, info, warn};

use crate::ai;
use crate::automations::{self, Facts, Trigger};
use crate::automod::{self, Candidate};
use crate::data::Data;
use crate::error::Error;
use crate::leveling::settings::{render_message, roles_on_level_up, Announce, LevelSettings};
use crate::leveling::LevelUp;
use crate::{appeals, applications, eventlog, giveaway, members, reaction_roles, starboard, suggestions, tickets, verification};

const SLOW_EVENT_MS: u128 = 200;

pub async fn handle(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    framework: poise::FrameworkContext<'_, Data, Error>,
    data: &Data,
) -> Result<(), Error> {
    let started = std::time::Instant::now();
    if let serenity::FullEvent::InteractionCreate { interaction } = event {
        crate::timings::start_click(interaction);
    }
    let result = crate::supervise::watch_polls(event.snake_case_name(), handle_inner(ctx, event, framework, data)).await;
    let ms = started.elapsed().as_millis();
    if ms >= SLOW_EVENT_MS {
        warn!(event = event.snake_case_name(), ms, "Yavaş gateway olayı");
    }
    result
}

async fn handle_inner(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    framework: poise::FrameworkContext<'_, Data, Error>,
    data: &Data,
) -> Result<(), Error> {
    match event {
        serenity::FullEvent::Ready { data_about_bot } => {
            info!(
                user = %data_about_bot.user.tag(),
                guilds = data_about_bot.guilds.len(),
                shard = ?data_about_bot.shard,
                "Discord'a bağlanıldı"
            );
        }
        serenity::FullEvent::Resume { .. } => {
            debug!("Gateway oturumu sürdürüldü");
        }
        // Davet takibi için başlangıç kullanım sayıları.
        serenity::FullEvent::GuildCreate { guild, is_new } => {
            // Bot yeni bir sunucuya eklendi: komutlar orada hemen görünsün.
            if *is_new == Some(true) && data.dev_guild_id.is_none() {
                info!(guild = %guild.id, name = %guild.name, "Bot yeni bir sunucuya eklendi");
                let modules = crate::commands::modules_of(&data.db, &data.settings, guild.id).await;
                crate::commands::register_guild(ctx, &framework.options.commands, guild.id, &modules).await;
            }
            // Kalabalık sunucuda Discord çevrimdışı üyelerin çoğunu göndermez; istenmezse doğum günü, ModMail ve
            // rol sayaçları onları görmez. Gelen parçaları serenity önbelleğe kendisi ekler.
            if data.members_intent && (guild.members.len() as u64) < guild.member_count {
                info!(guild = %guild.id, known = guild.members.len(), total = guild.member_count, "Eksik üye listesi istendi");
                ctx.shard.chunk_guild(guild.id, None, false, serenity::ChunkGuildFilter::None, None);
            }
            data.invites.refresh(&ctx.http, guild.id).await;
            crate::privacy::on_present(&data.redis, guild.id).await;
        }
        // `unavailable` = Discord kesintisi; değilse bot sunucudan çıkarıldı.
        serenity::FullEvent::GuildDelete { incomplete, .. } if !incomplete.unavailable => {
            crate::privacy::on_removed(&data.redis, incomplete.id).await;
        }
        serenity::FullEvent::InviteCreate { data: invite } => {
            if let Some(guild_id) = invite.guild_id {
                data.invites.on_create(guild_id, &invite.code, invite.inviter.as_ref().map(|u| u.id), invite.uses);
                eventlog::invite_changed(ctx, data, guild_id, &invite.code, invite.channel_id, invite.inviter.as_ref(), true).await;
            }
        }
        serenity::FullEvent::InviteDelete { data: invite } => {
            if let Some(guild_id) = invite.guild_id {
                data.invites.on_delete(guild_id, &invite.code);
                eventlog::invite_changed(ctx, data, guild_id, &invite.code, invite.channel_id, None, false).await;
            }
        }
        serenity::FullEvent::Message { new_message: msg } => {
            let Some(guild_id) = msg.guild_id else {
                // Bota özelden yazılan mesajlar ModMail'e gider.
                // Bekleyen başvuru dosyası varsa DM ona aittir.
                if !msg.author.bot && !applications::on_dm_file(ctx, data, msg).await {
                    crate::modmail::on_dm(ctx, data, msg).await;
                }
                return Ok(());
            };
            for player in data.players() {
                player.on_chat_message(&ctx.http, guild_id, msg);
            }
            // Klip kanalı: AxT Capture klipleri webhook ile gelir, bu yüzden aşağıdaki süzgeçten önce sayılır.
            if !msg.attachments.is_empty() && (msg.webhook_id.is_some() || !msg.author.bot) {
                crate::community::on_clip(ctx, data, guild_id, msg).await;
            }
            if msg.author.bot || msg.webhook_id.is_some() {
                crate::engage::on_bot_message(ctx, data, guild_id, msg).await;
                return Ok(());
            }
            let roles = msg.member.as_deref().map_or(&[][..], |m| m.roles.as_slice());

            let (content, attachments, media) = scanned(msg);
            if media.scan != 0 {
                whats_new(msg.id, None, media.scan);
            }
            let deleted = automod::inspect(
                ctx,
                data,
                Candidate {
                    guild_id,
                    channel_id: msg.channel_id,
                    message_id: msg.id,
                    author: &msg.author,
                    roles,
                    content: &content,
                    is_edit: false,
                    media,
                    attachments: &attachments,
                },
            )
            .await?;

            // Auto-mod'un sildiği mesajlar XP kazandırmaz ve yapay zekâya gitmez.
            if !deleted {
                crate::servertag::sync(ctx, data, guild_id, &msg.author, roles).await;
                // Kelime listesinin kaçırdığı gizlenmiş küfürler (ayar açıksa, yalnızca şüpheli mesajlarda).
                if crate::ai::assist::has_suspicious_tokens(&msg.content)
                    && crate::ai::assist::moderate(ctx, data, guild_id, msg, roles).await
                {
                    return Ok(());
                }
                if data.automod.has_invite(&msg.content) {
                    eventlog::invite_posted(ctx, data, guild_id, msg).await;
                }
                // Hayvan yakalama kanalı (ayar bellekte önbellekli; veritabanına gidilmez).
                if let Ok(cfg) = data.guild_configs.get(&data.db, guild_id).await {
                    if cfg.animal_channel == Some(msg.channel_id) {
                        data.animals.on_message(ctx, msg.channel_id).await;
                    }
                }
                crate::engage::on_thanks(ctx, data, guild_id, msg).await;
                // Ekonomi sohbet sandığı (ayar önbellekte; kapalıysa hemen döner).
                if let Ok(eco) = crate::economy::load_settings(&data.settings, &data.db, guild_id).await {
                    crate::economy::progress::on_message(ctx, &data.redis, guild_id, msg.channel_id, &eco).await;
                }
                // Rol yapma karakteri olarak yazıldıysa mesaj webhook ile yeniden gönderildi, asıl mesaj silindi.
                if crate::proxy::handle(ctx, data, guild_id, msg).await {
                    return Ok(());
                }
                // XP işlemi cevabı geciktirmesin: ikisi aynı anda yürür.
                let respond = async {
                    if crate::customcmd::handle(ctx, data, guild_id, msg, roles).await
                        || send_tag(ctx, data, guild_id, msg).await
                        || send_autoresponse(ctx, data, guild_id, msg).await
                    {
                        return Ok(());
                    }
                    ai::handle_message(ctx, data, guild_id, msg).await
                };
                let extras = async {
                    tokio::join!(
                        crate::community::on_message(ctx, data, guild_id, msg),
                        crate::modmail::on_staff_message(ctx, data, guild_id, msg),
                        tickets::on_message(ctx, &data.db, msg),
                        eventlog::remember(data, guild_id, msg),
                        crate::highlights::on_message(ctx, &data.db, guild_id, msg),
                        crate::ai::assist::on_ticket_message(ctx, data, guild_id, msg),
                        crate::ai::modules::on_message(ctx, data, guild_id, msg),
                        crate::achievements::bump(ctx, data, guild_id, &msg.author, crate::achievements::Kind::Messages, 1, Some(msg.channel_id)),
                        crate::analytics::record_message(&data.redis, guild_id, msg.channel_id, msg.author.id),
                        async {
                            let facts = Facts {
                                trigger: Trigger::Message,
                                channel: Some(msg.channel_id.get()),
                                content: &msg.content,
                                member_roles: roles,
                                attachments: automations::attachment_bits(&msg.attachments),
                                is_reply: msg.message_reference.is_some(),
                                ..Facts::default()
                            };
                            automations::run(ctx, data, automations::Event { message: Some(msg), ..automations::Event::new(guild_id, &msg.author, facts) }).await;
                        }
                    );
                };
                let ((), responded, ()) = tokio::join!(award_xp(ctx, data, guild_id, msg, roles), respond, extras);
                responded?;
            }
        }
        // Mesajı gönderdikten sonra düzenleyerek filtreyi atlatmayı engeller.
        serenity::FullEvent::MessageUpdate {
            event: update,
            ..
        } => {
            if let Some(guild_id) = update.guild_id {
                eventlog::message_edited(ctx, data, guild_id, update).await;
            }
            let (Some(guild_id), Some(author)) = (update.guild_id, &update.author) else {
                return Ok(());
            };
            let media = media_of(update.attachments.as_deref().unwrap_or_default(), update.embeds.as_deref().unwrap_or_default());
            // Discord'un içerik taraması bayrakları sonradan, içeriksiz bir güncellemeyle gelebilir.
            let content = match update.content.as_deref() {
                Some(content) => content,
                None if media.scan != 0 => "",
                None => return Ok(()),
            };
            let roles = update
                .member
                .as_ref()
                .and_then(|m| m.as_deref())
                .map_or(&[][..], |m| m.roles.as_slice());

            // Discord bağlantı önizlemesi yüklenince de "düzenlendi" gönderir; aynı mesaj ikinci kez cezalandırılmasın.
            let (edited, flagged) = whats_new(update.id, update.edited_timestamp, media.scan);
            if !edited && !flagged {
                return Ok(());
            }
            automod::inspect(
                ctx,
                data,
                Candidate {
                    guild_id,
                    channel_id: update.channel_id,
                    message_id: update.id,
                    author,
                    roles,
                    content,
                    is_edit: true,
                    media,
                    attachments: update.attachments.as_deref().unwrap_or_default(),
                },
            )
            .await?;
            if edited && update.content.is_some() && !author.bot {
                let mut message = Message::default();
                update.apply_to_message(&mut message);
                let facts = Facts {
                    trigger: Trigger::MessageEdited,
                    channel: Some(update.channel_id.get()),
                    content,
                    member_roles: roles,
                    attachments: automations::attachment_bits(update.attachments.as_deref().unwrap_or_default()),
                    is_reply: message.message_reference.is_some(),
                    ..Facts::default()
                };
                automations::run(ctx, data, automations::Event { message: Some(&message), ..automations::Event::new(guild_id, author, facts) }).await;
            }
        }
        serenity::FullEvent::MessageDelete {
            channel_id,
            deleted_message_id,
            guild_id: Some(guild_id),
        } => {
            let copy = eventlog::take_copy(data, *channel_id, *deleted_message_id).await;
            if let Some(copy) = copy.as_ref().filter(|c| !c.bot) {
                if automations::listens(data, *guild_id, Trigger::MessageDeleted).await {
                    run_deleted(ctx, data, *guild_id, *channel_id, copy).await;
                }
            }
            eventlog::message_deleted(ctx, data, *guild_id, *channel_id, *deleted_message_id, copy).await;
        }
        serenity::FullEvent::MessageDeleteBulk {
            channel_id,
            multiple_deleted_messages_ids,
            guild_id: Some(guild_id),
        } => {
            eventlog::messages_bulk_deleted(ctx, data, *guild_id, *channel_id, multiple_deleted_messages_ids.len()).await;
        }
        // Butonlar: custom_id önekine göre ilgili modüle.
        serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(component),
        } => {
            let id = component.data.custom_id.as_str();
            if id.starts_with(automations::BUTTON_PREFIX) {
                automations::on_button(ctx, data, component).await;
            } else if id.starts_with("ticket:") {
                tickets::handle_component(ctx, data, component).await?;
            } else if id.starts_with(crate::newsprefs::PREFIX) {
                crate::newsprefs::handle_component(ctx, data, component).await?;
            } else if reaction_roles::matches_component(id) {
                reaction_roles::handle_component(ctx, data, component).await?;
            } else if id.starts_with(giveaway::BUTTON_PREFIX) {
                giveaway::handle_button(ctx, data, component).await?;
            } else if id.starts_with(suggestions::BUTTON_PREFIX) {
                crate::starboard::one_at_a_time(component.message.id.get(), suggestions::handle_button(ctx, &data.db, component)).await?;
            } else if id.starts_with(crate::registration::PREFIX) {
                crate::registration::handle_component(ctx, data, component).await?;
            } else if id.starts_with(verification::PREFIX) {
                verification::handle_button(ctx, data, component).await?;
            } else if id.starts_with(appeals::PREFIX) {
                appeals::handle_button(ctx, data, component).await?;
            } else if id.starts_with(applications::PREFIX) {
                applications::handle_button(ctx, data, component).await?;
            } else if id.starts_with(crate::teamup::PREFIX) {
                crate::teamup::handle_button(ctx, &data.redis, component).await?;
            } else if id.starts_with(crate::polls::PREFIX) {
                crate::polls::handle_button(ctx, &data.redis, component).await?;
            } else if id.starts_with(crate::economy::progress::CRATE_PREFIX) {
                crate::economy::progress::on_button(ctx, &data.db, &data.redis, component).await?;
            } else if id.starts_with(crate::games::animals::PREFIX) {
                data.animals.handle_button(ctx, data, component).await?;
            } else if id.starts_with(crate::music::card::PREFIX) {
                let ctx = ctx.clone();
                let music = card_owner(data, component.guild_id, component.message.id).clone();
                let component = component.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::music::card::handle_button(&ctx, &music, &component).await {
                        tracing::warn!(error = ?e, "Müzik buton hatası");
                    }
                });
            } else if id.starts_with(crate::recording::PREFIX) {
                crate::recording::handle_button(ctx, component).await?;
            } else if id.starts_with(crate::voice_command::PREFIX) {
                crate::voice_command::handle_button(ctx, component).await?;
            } else if id.starts_with(crate::rsvp::POLL_PREFIX) {
                // Aynı mesaja sırayla: çift basış iki etkinlik açmaz, eski liste yeninin üstüne yazılmaz.
                crate::starboard::one_at_a_time(component.message.id.get(), crate::rsvp::handle_poll(ctx, data, component)).await?;
            } else if id.starts_with(crate::rsvp::PREFIX) {
                crate::starboard::one_at_a_time(component.message.id.get(), crate::rsvp::handle_component(ctx, data, component)).await?;
            } else if id.starts_with(crate::tempvoice::PREFIX) {
                crate::tempvoice::handle_component(ctx, data, component).await?;
            } else if id.starts_with(crate::commands::RECOMMEND_PREFIX) {
                crate::commands::handle_recommend(ctx, data, component).await?;
            } else if id.starts_with(crate::commands::TOD_PREFIX) {
                crate::commands::handle_tod(ctx, component).await?;
            } else if component.message.id.created_at().unix_timestamp() < started_unix(data) {
                // Oyun ve seçim düğmelerini bekleyen komut önceki süreçle bitti; Discord "Bu etkileşim başarısız oldu" derdi.
                let reply = serenity::CreateInteractionResponseMessage::new()
                    .content("⌛ Bot yeniden başladığı için bu düğme artık çalışmıyor. Komutu yeniden kullanabilirsin.")
                    .ephemeral(true);
                component.create_response(&ctx.http, serenity::CreateInteractionResponse::Message(reply)).await?;
            }
        }
        // Form pencereleri (doğrulama sorusu, başvuru, itiraz).
        serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Modal(modal),
        } => {
            let id = modal.data.custom_id.as_str();
            if id.starts_with(crate::music::card::PREFIX) {
                let ctx = ctx.clone();
                let music = match &modal.message {
                    Some(message) => card_owner(data, modal.guild_id, message.id),
                    None => &data.music,
                }
                .clone();
                let modal = modal.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::music::card::handle_modal(&ctx, &music, &modal).await {
                        tracing::warn!(error = ?e, "Müzik modal hatası");
                    }
                });
            } else if id.starts_with(crate::registration::PREFIX) {
                crate::registration::handle_modal(ctx, data, modal).await?;
            } else if id.starts_with(verification::PREFIX) {
                verification::handle_modal(ctx, data, modal).await?;
            } else if id.starts_with(appeals::PREFIX) {
                appeals::handle_modal(ctx, data, modal).await?;
            } else if id.starts_with(crate::tempvoice::PREFIX) {
                crate::tempvoice::handle_modal(ctx, data, modal).await?;
            } else if id.starts_with(applications::PREFIX) {
                applications::handle_modal(ctx, data, modal).await?;
            } else if id.starts_with(tickets::FORM_PREFIX) {
                tickets::handle_modal(ctx, data, modal).await?;
            }
        }
        // Starboard: ⭐ ve ek panolar senkronize edilir.
        serenity::FullEvent::ReactionAdd { add_reaction: reaction } => {
            if let Some(guild_id) = reaction.guild_id {
                starboard::on_reaction_event(ctx, data, guild_id, reaction.channel_id, reaction.message_id, &reaction.emoji).await;
            }
            reaction_roles::on_reaction(ctx, data, reaction, true).await;
            if let (Some(guild_id), Some(member)) = (reaction.guild_id, reaction.member.as_ref()) {
                crate::achievements::bump(ctx, data, guild_id, &member.user, crate::achievements::Kind::Reactions, 1, Some(reaction.channel_id)).await;
                let emoji = match &reaction.emoji {
                    serenity::ReactionType::Unicode(text) => reaction_roles::emoji_key(text),
                    serenity::ReactionType::Custom { id, .. } => Some(id.to_string()),
                    _ => None,
                };
                let message = automations::reaction_message(ctx, data, guild_id, reaction).await;
                let count = message.as_ref().and_then(|m| m.reactions.iter().find(|r| r.reaction_type == reaction.emoji)).map(|r| u32::try_from(r.count).unwrap_or(u32::MAX));
                let facts = Facts {
                    trigger: Trigger::Reaction,
                    channel: Some(reaction.channel_id.get()),
                    content: message.as_ref().map_or("", |m| m.content.as_str()),
                    emoji: emoji.as_deref(),
                    member_roles: &member.roles,
                    reactions: count,
                    ..Facts::default()
                };
                let event = automations::Event { message: message.as_ref(), reaction: Some(reaction), ..automations::Event::new(guild_id, &member.user, facts) };
                automations::run(ctx, data, event).await;
            }
        }
        serenity::FullEvent::ReactionRemove { removed_reaction: reaction } => {
            if let Some(guild_id) = reaction.guild_id {
                starboard::on_reaction_event(ctx, data, guild_id, reaction.channel_id, reaction.message_id, &reaction.emoji).await;
            }
            reaction_roles::on_reaction(ctx, data, reaction, false).await;
        }
        serenity::FullEvent::ReactionRemoveEmoji { removed_reactions: reaction } => {
            if let Some(guild_id) = reaction.guild_id {
                starboard::on_reaction_emoji_removed(ctx, data, guild_id, reaction.channel_id, reaction.message_id, &reaction.emoji).await;
            }
        }
        serenity::FullEvent::ReactionRemoveAll { channel_id, removed_from_message_id } => {
            let guild_id = ctx
                .cache
                .guilds()
                .into_iter()
                .find(|g| ctx.cache.guild(*g).is_some_and(|g| g.channels.contains_key(channel_id)));
            if let Some(guild_id) = guild_id {
                starboard::on_reactions_cleared(ctx, data, guild_id, *channel_id, *removed_from_message_id).await;
            }
        }
        serenity::FullEvent::VoiceStateUpdate { old, new } => {
            // Birbirinden bağımsız işler: biri (oda açma, log gönderme) yavaşsa diğerlerini bekletmesin.
            let music = async {
                if let Some(guild_id) = new.guild_id {
                    for player in data.players() {
                        player.on_voice_state_update(ctx, guild_id).await;
                    }
                }
            };
            tokio::join!(
                music,
                data.tempvoice.on_voice_update(ctx, data, new),
                crate::achievements::on_voice(ctx, data, new),
                automations::on_voice(ctx, data, old.as_ref(), new),
                eventlog::voice_changed(ctx, data, old.as_ref(), new),
            );
        }
        serenity::FullEvent::GuildMemberAddition { new_member } => {
            if new_member.user.bot {
                crate::antinuke::on_bot_join(ctx, data, new_member.guild_id, new_member.user.id).await;
            }
            members::on_join(ctx, data, new_member).await?;
            crate::nickguard::check(ctx, data, new_member.guild_id, &new_member.user, new_member.nick.as_deref(), &new_member.roles).await;
            crate::community::on_join(ctx, data, new_member).await;
            crate::community::member_flow(&data.redis, new_member.guild_id, true).await;
            crate::community::track_member(&data.redis, new_member.guild_id, new_member.user.id, true).await;
            crate::analytics::record_member_join(&data.redis, new_member.guild_id).await;
            let _ = data.event_bus.send(crate::panel::RealtimeEvent::MemberFlow {
                guild_id: new_member.guild_id.get(),
                joined: true,
                tag: new_member.user.tag(),
            });
            let facts = Facts { trigger: Trigger::MemberJoin, ..Facts::default() };
            automations::run(ctx, data, automations::Event::new(new_member.guild_id, &new_member.user, facts)).await;
        }
        serenity::FullEvent::GuildMemberRemoval {
            guild_id,
            user,
            member_data_if_available,
        } => {
            if let Err(e) = crate::invites::on_leave(&data.db, &data.settings, *guild_id, user.id).await {
                warn!(guild = %guild_id, error = ?e, "Davet kaydı güncellenemedi");
            }
            crate::antinuke::record(ctx, data, *guild_id, crate::antinuke::Kind::Kick, Some(user.id)).await;
            crate::community::member_flow(&data.redis, *guild_id, false).await;
            crate::community::track_member(&data.redis, *guild_id, user.id, false).await;
            crate::analytics::record_member_leave(&data.redis, *guild_id).await;
            let _ = data.event_bus.send(crate::panel::RealtimeEvent::MemberFlow {
                guild_id: guild_id.get(),
                joined: false,
                tag: user.tag(),
            });
            if let Some(member) = member_data_if_available {
                crate::community::on_leave(data, *guild_id, user.id, &member.roles).await;
            }
            reset_xp_on_leave(data, *guild_id, user).await;
            members::on_leave(ctx, data, *guild_id, user, member_data_if_available.as_ref()).await?;
            let facts = Facts { trigger: Trigger::MemberLeave, ..Facts::default() };
            automations::run(ctx, data, automations::Event::new(*guild_id, user, facts)).await;
        }
        serenity::FullEvent::GuildMemberUpdate {
            old_if_available,
            event: update,
            ..
        } => {
            eventlog::member_updated(ctx, data, old_if_available.as_ref(), update).await;
            if !crate::quarantine::hold_roles(ctx, data, update.guild_id, update.user.id, &update.roles).await {
                crate::servertag::sync(ctx, data, update.guild_id, &update.user, &update.roles).await;
            }
            let name_changed = old_if_available.as_ref().is_none_or(|old| {
                old.nick != update.nick || old.user.global_name != update.user.global_name || old.user.name != update.user.name
            });
            if name_changed {
                crate::nickguard::check(ctx, data, update.guild_id, &update.user, update.nick.as_deref(), &update.roles).await;
            }
            if let Some(old) = old_if_available {
                if old.premium_since.is_none() && update.premium_since.is_some() {
                    crate::community::on_boost(ctx, data, update.guild_id, &update.user).await;
                    crate::achievements::bump(ctx, data, update.guild_id, &update.user, crate::achievements::Kind::Boosts, 1, None).await;
                }
            }
            if let Some(old) = old_if_available {
                let gained: Vec<RoleId> = update.roles.iter().filter(|r| !old.roles.contains(r)).copied().collect();
                if !gained.is_empty() {
                    crate::antinuke::on_member_roles_added(ctx, data, update.guild_id, update.user.id, &gained).await;
                    let count = u64::try_from(gained.len()).unwrap_or(0);
                    crate::achievements::bump(ctx, data, update.guild_id, &update.user, crate::achievements::Kind::RolesGained, count, None).await;
                }
                let added = update.roles.iter().filter(|r| !old.roles.contains(r)).map(|r| (Trigger::RoleAdded, *r));
                let removed = old.roles.iter().filter(|r| !update.roles.contains(r)).map(|r| (Trigger::RoleRemoved, *r));
                for (trigger, role) in added.chain(removed).collect::<Vec<_>>() {
                    let facts = Facts { trigger, role: Some(role.get()), member_roles: &update.roles, ..Facts::default() };
                    automations::run(ctx, data, automations::Event::new(update.guild_id, &update.user, facts)).await;
                }
            }
        }
        serenity::FullEvent::GuildBanAddition { guild_id, banned_user } => {
            eventlog::ban_changed(ctx, data, *guild_id, banned_user, true).await;
            crate::antinuke::record(ctx, data, *guild_id, crate::antinuke::Kind::Ban, None).await;
        }
        serenity::FullEvent::GuildBanRemoval { guild_id, unbanned_user } => {
            // Elle kaldırılan süreli yasağın görevi, üye sonra yeniden yasaklanırsa o yasağı kaldırmasın.
            if let Err(e) = data.scheduler.cancel_unban(*guild_id, unbanned_user.id).await {
                tracing::warn!(guild = %guild_id, error = ?e, "Kalkan yasağın bekleyen görevi silinemedi");
            }
            eventlog::ban_changed(ctx, data, *guild_id, unbanned_user, false).await;
        }
        serenity::FullEvent::GuildRoleCreate { new } => {
            eventlog::role_created(ctx, data, new).await;
            crate::antinuke::on_role_permissions(ctx, data, new.guild_id, new, None).await;
        }
        serenity::FullEvent::GuildRoleUpdate { old_data_if_available, new } => {
            eventlog::role_updated(ctx, data, old_data_if_available.as_ref(), new).await;
            // Eski yetkiler bilinmiyorsa (önbellekte yok) yükseltme anlaşılamaz; atlanır.
            if let Some(old) = old_data_if_available {
                crate::antinuke::on_role_permissions(ctx, data, new.guild_id, new, Some(old.permissions)).await;
            }
        }
        serenity::FullEvent::WebhookUpdate { guild_id, belongs_to_channel_id } => {
            eventlog::webhooks_changed(ctx, data, *guild_id, *belongs_to_channel_id).await;
            crate::antinuke::on_webhook(ctx, data, *guild_id).await;
        }
        serenity::FullEvent::GuildRoleDelete { guild_id, removed_role_id, removed_role_data_if_available } => {
            eventlog::role_deleted(ctx, data, *guild_id, *removed_role_id, removed_role_data_if_available.as_ref()).await;
            crate::antinuke::record(ctx, data, *guild_id, crate::antinuke::Kind::RoleDelete, None).await;
            crate::cleanup::role_deleted(ctx, data, *guild_id, *removed_role_id).await;
        }
        serenity::FullEvent::ThreadMembersUpdate { thread_members_update } => {
            // Üye bir alt başlığa katıldı (GUILD_MEMBERS izni açıksa gelir).
            for added in &thread_members_update.added_members {
                let user = added.member.as_ref().map(|m| m.user.clone()).or_else(|| ctx.cache.user(added.user_id).map(|u| u.clone()));
                if let Some(user) = user {
                    crate::achievements::bump(ctx, data, thread_members_update.guild_id, &user, crate::achievements::Kind::ThreadJoins, 1, None).await;
                }
            }
        }
        serenity::FullEvent::ThreadCreate { thread } => {
            // Bot var olan bir alt başlığa eklendiğinde de bu olay gelir; yalnızca yeni açılanlar sayılır.
            let fresh = thread.id.created_at().unix_timestamp() + 15 > serenity::Timestamp::now().unix_timestamp();
            if fresh {
                eventlog::thread_changed(ctx, data, thread.guild_id, None, thread.id, thread.parent_id, true).await;
            }
            let owner = thread.owner_id.and_then(|id| ctx.cache.user(id).map(|u| u.clone()));
            if let (true, Some(owner)) = (fresh, owner) {
                crate::achievements::bump(ctx, data, thread.guild_id, &owner, crate::achievements::Kind::Threads, 1, Some(thread.id)).await;
                let facts = Facts { trigger: Trigger::ThreadCreated, channel: thread.parent_id.map(ChannelId::get), ..Facts::default() };
                let event = automations::Event::new(thread.guild_id, &owner, facts);
                // Mesaj eylemi alt başlığın içine gider; koşuldaki kanal ise ana kanaldır.
                run_in_thread(ctx, data, event, thread.id).await;
            }
        }
        serenity::FullEvent::ThreadUpdate { old, new } => {
            eventlog::thread_updated(ctx, data, old.as_ref(), new).await;
        }
        serenity::FullEvent::ThreadDelete { thread, full_thread_data } => {
            let name = full_thread_data.as_ref().map(|t| t.name.as_str());
            eventlog::thread_changed(ctx, data, thread.guild_id, name, thread.id, Some(thread.parent_id), false).await;
        }
        serenity::FullEvent::GuildStickersUpdate { guild_id, current_state } => {
            eventlog::stickers_updated(ctx, data, *guild_id, current_state.len()).await;
        }
        serenity::FullEvent::ChannelCreate { channel } => {
            eventlog::channel_created(ctx, data, channel).await;
            crate::antinuke::record(ctx, data, channel.guild_id, crate::antinuke::Kind::ChannelCreate, None).await;
        }
        serenity::FullEvent::ChannelUpdate { old, new } => {
            eventlog::channel_updated(ctx, data, old.as_ref(), new).await;
        }
        serenity::FullEvent::GuildUpdate { old_data_if_available, new_data } => {
            let old = old_data_if_available.as_ref().map(|g| (g.name.clone(), g.icon_url()));
            eventlog::guild_updated(ctx, data, old, new_data).await;
            // Önceki hâl önbellekte yoksa değişiklik anlaşılamaz.
            if let Some(before) = old_data_if_available.as_ref().filter(|g| g.vanity_url_code != new_data.vanity_url_code) {
                crate::antinuke::on_vanity(ctx, data, new_data.id, before.vanity_url_code.as_deref(), new_data.vanity_url_code.as_deref()).await;
            }
            crate::incidents::on_guild_update(ctx, data, new_data.id, old_data_if_available.as_ref().and_then(|g| g.incidents_data), new_data.incidents_data).await;
        }
        serenity::FullEvent::GuildEmojisUpdate { guild_id, current_state } => {
            eventlog::emojis_updated(ctx, data, *guild_id, current_state.len()).await;
        }
        serenity::FullEvent::ChannelDelete { channel, .. } => {
            eventlog::channel_deleted(ctx, data, channel).await;
            // Aynı anda: yedekten geri kurma, koruyucunun açtığı kanalı görsün de ikincisini açmasın.
            tokio::join!(
                crate::antinuke::record(ctx, data, channel.guild_id, crate::antinuke::Kind::ChannelDelete, None),
                crate::antinuke::keep_channel(ctx, data, channel)
            );
            crate::cleanup::channel_deleted(ctx, data, channel.guild_id, channel.id).await;
            tickets::on_channel_deleted(&data.db, channel.id).await?;
            crate::statchannels::on_channel_deleted(&data.db, channel.id).await?;
            data.tempvoice.forget(&data.db, channel.id).await?;
        }
        _ => {}
    }

    Ok(())
}

/// Bu sürecin başladığı an (unix sn).
fn started_unix(data: &Data) -> i64 {
    serenity::Timestamp::now().unix_timestamp() - i64::try_from(data.started_at.elapsed().as_secs()).unwrap_or(0)
}

/// Alt başlık otomasyonları: koşullar ana kanala göre denetlenir, mesaj alt başlığa gönderilir.
async fn run_in_thread(ctx: &serenity::Context, data: &Data, event: automations::Event<'_>, thread: ChannelId) {
    automations::run_with_target(ctx, data, event, Some(thread)).await;
}

/// Eklerin tür özeti (kısıtlı kanal denetimi için).
/// "Mesaj silindiğinde" otomasyonları, mesajın Redis'teki kopyasıyla.
async fn run_deleted(ctx: &serenity::Context, data: &Data, guild_id: GuildId, channel_id: ChannelId, copy: &eventlog::Remembered) {
    let author = match serenity::UserId::new(copy.author_id.max(1)).to_user(ctx).await {
        Ok(author) => author,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Silinen mesajın yazarı alınamadı, otomasyon çalışmadı");
            return;
        }
    };
    let roles = ctx.cache.guild(guild_id).and_then(|g| g.members.get(&author.id).map(|m| m.roles.clone())).unwrap_or_default();
    let facts = Facts {
        trigger: Trigger::MessageDeleted,
        channel: Some(channel_id.get()),
        content: &copy.content,
        member_roles: &roles,
        attachments: copy.attachments,
        is_reply: copy.is_reply,
        ..Facts::default()
    };
    automations::run(ctx, data, automations::Event::new(guild_id, &author, facts)).await;
}

/// Mesaj güncellemesinde yeni ne var: (üye düzenledi mi, içerik taraması yeni işaret koydu mu)? Discord bağlantı
/// önizlemesi yüklenince ve mesaj sabitlenince de güncelleme gönderir; bunlar eski düzenleme zamanını taşır.
fn whats_new(id: serenity::MessageId, edited: Option<serenity::Timestamp>, scan: u64) -> (bool, bool) {
    type Seen = (Option<serenity::Timestamp>, u64, Instant);
    static SEEN: LazyLock<DashMap<serenity::MessageId, Seen>> = LazyLock::new(DashMap::new);
    const RECENT: Duration = Duration::from_secs(600);
    if SEEN.len() > 1_000 {
        SEEN.retain(|_, seen| seen.2.elapsed() < RECENT);
    }
    let edited = edited.filter(|at| at.unix_timestamp() > serenity::Timestamp::now().unix_timestamp() - 600);
    let mut seen = SEEN.entry(id).or_insert((None, 0, Instant::now()));
    let new = (edited.is_some() && edited != seen.0, scan & !seen.1 != 0);
    *seen = (edited.or(seen.0), seen.1 | scan, Instant::now());
    new
}

/// Otomatik moderasyonun bakacağı metin, ekler ve medya: iletilen mesajın içeriği de sayılır, yoksa yasaklı davet
/// ya da resim başka yerden iletilerek paylaşılabilirdi.
fn scanned(msg: &serenity::Message) -> (Cow<'_, str>, Cow<'_, [serenity::Attachment]>, crate::automod::rules::Media) {
    if msg.message_snapshots.is_empty() {
        return (Cow::Borrowed(&msg.content), Cow::Borrowed(&msg.attachments), media_of(&msg.attachments, &msg.embeds));
    }
    let (mut content, mut attachments, mut embeds) = (msg.content.clone(), msg.attachments.clone(), msg.embeds.clone());
    for forwarded in &msg.message_snapshots {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&forwarded.content);
        attachments.extend_from_slice(&forwarded.attachments);
        embeds.extend_from_slice(&forwarded.embeds);
    }
    let media = media_of(&attachments, &embeds);
    (Cow::Owned(content), Cow::Owned(attachments), media)
}

fn media_of(attachments: &[serenity::Attachment], embeds: &[serenity::Embed]) -> crate::automod::rules::Media {
    use crate::automod::rules::scan;
    let mut media = crate::automod::rules::Media::default();
    for attachment in attachments {
        media.add(attachment.content_type.as_deref(), &attachment.filename);
        media.scan |= attachment.flags & scan::ANY;
    }
    for embed in embeds {
        media.scan |= embed.flags & scan::ANY;
    }
    media
}

/// Otomatik cevap kuralına uyuyorsa cevaplar; cevapladıysa `true`.
async fn send_autoresponse(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) -> bool {
    match data.autoresponder.response_for(&data.db, guild_id, msg.channel_id, msg.author.id, &msg.content).await {
        Ok(Some(template)) => {
            let guild = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
            let vars = [
                ("kullanıcı", msg.author.id.mention().to_string()),
                ("kullanici", msg.author.id.mention().to_string()),
                ("isim", msg.author.global_name.clone().unwrap_or_else(|| msg.author.name.clone())),
                ("kanal", msg.channel_id.mention().to_string()),
                ("sunucu", guild),
            ];
            let text = crate::script::run(&data.redis, guild_id, &template, &vars, &[]).await;
            if text.trim().is_empty() {
                return true;
            }
            let reply = serenity::CreateMessage::new()
                .content(text)
                .reference_message(msg)
                .allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![msg.author.id]));
            if let Err(e) = msg.channel_id.send_message(&ctx.http, reply).await {
                debug!(channel = %msg.channel_id, error = %e, "Otomatik cevap gönderilemedi");
            }
            true
        }
        Ok(None) => false,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Otomatik cevaplar okunamadı");
            false
        }
    }
}

/// `!ad` bir etiketse içeriğini gönderir; gönderildiyse `true`.
async fn send_tag(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) -> bool {
    // Çoğu mesaj `!` ile başlamaz; bunlar için hiçbir iş yapılmaz.
    if !msg.content.starts_with(crate::tags::PREFIX) {
        return false;
    }
    match data.tags.for_message(&data.db, guild_id, &msg.content).await {
        Ok(Some(content)) => {
            // Etiketi "Mesajları Yönet" izni olan biri yazar; @everyone / rol etiketi bot üzerinden çalışmasın
            // (yazanın kendi etiketleme izni olmayabilir) ve herkes `!ad` ile tekrar tekrar tetikleyebilir.
            let message = serenity::CreateMessage::new().content(content).allowed_mentions(serenity::CreateAllowedMentions::new());
            if let Err(e) = msg.channel_id.send_message(&ctx.http, message).await {
                debug!(channel = %msg.channel_id, error = %e, "Etiket gönderilemedi");
            }
            true
        }
        Ok(None) => false,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Etiketler okunamadı");
            false
        }
    }
}

/// XP verir; seviye atlandıysa duyurur ve ödül rollerini verir.
/// Hatalar mesaj akışını etkilememesi için sadece loglanır.
async fn award_xp(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message, roles: &[RoleId]) {
    // XP'siz kanal (veya kategorisi / alt başlığın ana kanalı) ya da rol.
    let channels: Vec<ChannelId> = ctx.cache.guild(guild_id).map_or_else(
        || vec![msg.channel_id],
        |guild| {
            let parent_of = |id: ChannelId| {
                guild
                    .channels
                    .get(&id)
                    .and_then(|c| c.parent_id)
                    .or_else(|| guild.threads.iter().find(|t| t.id == id).and_then(|t| t.parent_id))
            };
            let parent = parent_of(msg.channel_id);
            let grandparent = parent.and_then(parent_of);
            [Some(msg.channel_id), parent, grandparent].into_iter().flatten().collect()
        },
    );
    let settings = match data.settings.get::<LevelSettings>(&data.db, guild_id).await {
        Ok(settings) => settings,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Seviye ayarları okunamadı, varsayılan kullanılıyor");
            std::sync::Arc::new(LevelSettings::default())
        }
    };
    if !settings.enabled {
        return;
    }
    match data.leveling.is_excluded(&data.db, guild_id, &channels, roles, &settings).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => warn!(guild = %guild_id, error = ?e, "XP muafiyetleri okunamadı"),
    }

    let level_up = match data
        .leveling
        .on_message(&data.db, &data.redis, guild_id, msg.author.id, crate::economy::items::boosted_rate(guild_id, msg.author.id, settings.effective_rate(&roles.iter().map(|r| r.get()).collect::<Vec<_>>())))
        .await
    {
        Ok(Some(level_up)) => level_up,
        Ok(None) => return,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "XP verilemedi");
            return;
        }
    };
    let LevelUp { old, new } = level_up;
    let level = new.to_string();
    let facts = Facts { trigger: Trigger::LevelUp, channel: Some(msg.channel_id.get()), content: &level, member_roles: roles, ..Facts::default() };
    automations::run(ctx, data, automations::Event { message: Some(msg), ..automations::Event::new(guild_id, &msg.author, facts) }).await;

    let (earned, outdated): (Vec<RoleId>, Vec<RoleId>) = match data.leveling.rewards(&data.db, guild_id).await {
        Ok(rewards) => roles_on_level_up(&rewards, old, new, settings.stack_rewards),
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Seviye ödülleri okunamadı");
            (Vec::new(), Vec::new())
        }
    };
    // "Sadece en yüksek ödül" ayarında eski ödül rolleri geri alınır.
    for role in outdated.into_iter().filter(|r| roles.contains(r)) {
        crate::members::take_role(&ctx.http, &data.db, guild_id, msg.author.id, role, "Daha yüksek seviye ödülü kazanıldı").await;
    }

    let earned = reaction_roles::safe_roles(ctx, guild_id, earned);
    let mut granted = Vec::new();
    for role in earned {
        if crate::members::reward_role(&ctx.http, &data.db, guild_id, msg.author.id, role, "Seviye ödülü").await {
            granted.push(role);
        }
    }

    if settings.announce == Announce::Off {
        return;
    }
    let guild_name = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let name = msg.author.global_name.clone().unwrap_or_else(|| msg.author.name.clone());
    let mut text = render_message(settings.template(), &msg.author.id.mention().to_string(), &name, new, &guild_name);
    if !granted.is_empty() {
        let roles = granted
            .iter()
            .map(|r| r.mention().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!(" Yeni rol: {roles}"));
    }
    // Şablon yönetici tarafından yazılır; yine de sadece seviye atlayan kişi etiketlenir.
    let mut message = serenity::CreateMessage::new()
        .content(text)
        .allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![msg.author.id]));
    if settings.levelup_card {
        let role = ctx.cache.guild(guild_id).and_then(|g| {
            let names: Vec<String> = granted.iter().filter_map(|r| g.roles.get(r).map(|r| r.name.clone())).collect();
            (!names.is_empty()).then(|| names.join(", "))
        });
        if let Some(jpeg) = levelup_card(data, guild_id, &msg.author, old, new, role).await {
            message = message.add_file(serenity::CreateAttachment::bytes(jpeg, "seviye-atladi.jpg"));
        }
    }
    let sent = match settings.announce {
        Announce::Dm => msg.author.direct_message(ctx, message).await.map(|_| ()),
        Announce::Channel => {
            let target = settings.announce_channel.filter(|id| *id != 0).map_or(msg.channel_id, ChannelId::new);
            target.send_message(&ctx.http, message).await.map(|_| ())
        }
        Announce::Current | Announce::Off => msg.channel_id.send_message(&ctx.http, message).await.map(|_| ()),
    };
    if let Err(e) = sent {
        debug!(channel = %msg.channel_id, error = %e, "Seviye duyurusu gönderilemedi");
    }
}

/// Seviye atlama kartı (üyenin / sunucunun kart görünümüyle); çizilemezse `None` ve duyuru kartsız gider.
/// Ayar açıksa ayrılan üyenin XP'si silinir.
async fn reset_xp_on_leave(data: &Data, guild_id: GuildId, user: &serenity::User) {
    let Ok(settings) = data.settings.get::<LevelSettings>(&data.db, guild_id).await else { return };
    if !settings.reset_on_leave || user.bot {
        return;
    }
    match data.leveling.reset_member(&data.db, &data.redis, guild_id, user.id).await {
        Ok(()) => info!(guild = %guild_id, user = %user.id, "Ayrılan üyenin XP'si silindi"),
        Err(e) => warn!(guild = %guild_id, user = %user.id, error = ?e, "Ayrılan üyenin XP'si silinemedi"),
    }
}

pub async fn levelup_card(data: &Data, guild_id: serenity::GuildId, user: &serenity::User, old: u32, new: u32, role: Option<String>) -> Option<Vec<u8>> {
    let style = crate::rankcard::style_for(&data.db, &data.settings, guild_id, user.id).await;
    let total = data.leveling.rank(&data.db, &data.redis, guild_id, user.id).await.map_or(0, |r| r.total_xp);
    let progress = crate::leveling::formula::progress(total);
    let card = crate::cards::LevelUpCard {
        name: user.global_name.clone().unwrap_or_else(|| user.name.clone()),
        old,
        new,
        role,
        current: progress.current,
        needed: progress.needed,
        accent: style.accent,
        font: style.font,
    };
    let backdrop = async {
        match style.background.as_deref() {
            Some(url) => crate::cards::fetch_image(url).await,
            None => None,
        }
    };
    let (avatar, backdrop) = tokio::join!(crate::members::avatar_image(user), backdrop);
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    tokio::task::spawn_blocking(move || crate::cards::render_levelup(&card, avatar.as_ref(), backdrop.as_ref())).await.ok()?.ok()
}

/// Müzik kartının sahibi çalar (yardımcı botun kartı yardımcıyı yönetir).
fn card_owner(data: &Data, guild_id: Option<serenity::GuildId>, message: serenity::MessageId) -> &crate::music::Music {
    guild_id.and_then(|g| data.players().find(|p| p.owns_card(g, message))).unwrap_or(&data.music)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_edits_and_new_flags_are_news() {
        let id = serenity::MessageId::new(77);
        let now = serenity::Timestamp::now().unix_timestamp();
        let at = |secs: i64| serenity::Timestamp::from_unix_timestamp(now + secs).ok();
        assert_eq!(whats_new(id, None, 0), (false, false), "bağlantı önizlemesi");
        assert_eq!(whats_new(id, at(0), 0), (true, false), "düzenleme");
        assert_eq!(whats_new(id, at(0), 0), (false, false), "düzenlenen mesajın önizlemesi");
        assert_eq!(whats_new(id, at(5), 4), (true, true), "ikinci düzenleme");
        assert_eq!(whats_new(id, at(5), 4), (false, false), "aynı işaret");
        assert_eq!(whats_new(serenity::MessageId::new(78), at(-86_400), 0), (false, false), "eskiden düzenlenmiş mesaj sabitlendi");
    }

    #[test]
    fn forwarded_content_is_scanned() -> anyhow::Result<()> {
        let mut msg = Message::default();
        msg.message_snapshots.push(serde_json::from_value(serde_json::json!({
            "content": "gel discord.gg/abc", "timestamp": "2026-12-22T10:00:00Z", "edited_timestamp": null, "mentions": [], "embeds": [], "type": 0,
            "attachments": [{ "id": "1", "filename": "a.png", "size": 5, "url": "u", "proxy_url": "u", "content_type": "image/png" }]
        }))?);
        let (content, attachments, media) = scanned(&msg);
        assert_eq!((content.as_ref(), attachments.len(), media.images), ("gel discord.gg/abc", 1, 1));
        Ok(())
    }
}
