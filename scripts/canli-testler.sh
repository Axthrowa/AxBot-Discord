#!/usr/bin/env bash
# Yoksayılan canlı testleri çalıştırır: gerçek veritabanı, Redis ve dış siteler. Yaklaşık 1 dakika sürer.
# Kullanım (Git Bash, proje klasöründe): cargo test --no-run && bash scripts/canli-testler.sh
# Bota dokunmaz: `axbot_onizleme` veritabanı, Redis'in 1 numaralı bölmesi ve sahte Discord token'ı kullanılır.
set -u
cd "$(dirname "$0")/.." || exit 1
bin=$(ls -t target/debug/build/discord-bot/*/out/discord_bot-*.exe target/debug/deps/discord_bot-*.exe 2>/dev/null | head -1)
[ -n "$bin" ] || { echo "Önce: cargo test --no-run"; exit 1; }
value() { grep -E "^$1=" .env | head -1 | cut -d= -f2- | tr -d '\r"'; }
export DATABASE_URL="$(value DATABASE_URL | sed 's#/[^/]*$#/axbot_onizleme#')"
export REDIS_URL="$(value REDIS_URL | sed -E 's#^(rediss?://[^/]*).*#\1/1#')"
export DISCORD_TOKEN="MQ.sahte.deneme" PATH="$PWD/tools:$PATH"
logs=$(mktemp -d); export CARD_PREVIEW_DIR="$logs"

group() {
    for name in "$@"; do
        # Adı değişen test "0 test geçti" diye sessizce atlanmasın.
        if timeout 100 "$bin" "$name" --ignored --nocapture > "$logs/$name.log" 2>&1 && grep -q "ok. [1-9]" "$logs/$name.log"; then echo "geçti  $name"; else echo "KALDI  $name  ($logs/$name.log)"; fi
    done
}
# SQL testleri aynı sahte sunucuyu (1) kullanır: kendi aralarında sırayla.
group live_forms_sql live_autoresponder live_animals_sql live_listens_sql live_economy_flow live_stock_trades live_inbox_items live_guild_purge live_bets_are_held live_timed_bans live_unpaid_achievement live_reward_roles live_temp_roles live_simultaneous_changes live_simultaneous_warnings live_quarantine_keeps live_backup_skips live_birthday_removal live_giveaway_survives live_web_form live_query_latency &
group live_potion_survives live_unpaid_job live_crate_opens live_unpaid_quest live_lock_remembers live_bitrate_is_remembered live_poll_survives live_sticky_is_remembered live_news_repeats live_xp_gains live_timings_survive live_ffmpeg_filters live_dns_is_fast live_default_sound live_card_preview live_phishing_list &
group live_catalog live_feelm live_feeds live_news_sources live_machine_translate &
group live_innertube_search live_resolves_youtube_channel live_reads_youtube_playlist live_playlist_enqueue live_finds_lists &
group live_music_extras live_soundcloud_plays live_blocked_youtube live_resolves_and_decodes live_warm_download &
group live_ai_answers live_news_ai_summary &
wait
