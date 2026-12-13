-- Hazır başarımlar kademeli oldu (Bronz/Gümüş/Altın/Elmas). Eski tek kademeli kayıtlar
-- yeni kademe anahtarına taşınır; kimse kazandığı rozeti kaybetmez.
-- Yeni karşılığı zaten kazanılmış (ör. voice_60 → voice_20) kayıtlar silinir.
INSERT INTO member_achievements (guild_id, user_id, key, unlocked_at)
SELECT guild_id, user_id, m.new_key, unlocked_at
FROM member_achievements
JOIN (VALUES
    ('msg_1000', 'msg_100:1'), ('msg_10000', 'msg_100:2'), ('msg_100000', 'msg_100:3'),
    ('react_100', 'react_10:1'), ('react_500', 'react_10:2'), ('react_1000', 'react_10:3'),
    ('voice_60', 'voice_20'), ('voice_180', 'voice_20:1'), ('voice_720', 'voice_20:2'), ('voice_1440', 'voice_20:3'),
    ('thread_10', 'thread_5:1'), ('thread_25', 'thread_5:2'),
    ('gw_25', 'gw_5:1'),
    ('buy_10', 'buy_1:1')
) AS m(old_key, new_key) ON key = m.old_key
ON CONFLICT DO NOTHING;

DELETE FROM member_achievements
WHERE key IN ('msg_1000', 'msg_10000', 'msg_100000', 'react_100', 'react_500', 'react_1000',
              'voice_60', 'voice_180', 'voice_720', 'voice_1440', 'thread_10', 'thread_25', 'gw_25', 'buy_10');
