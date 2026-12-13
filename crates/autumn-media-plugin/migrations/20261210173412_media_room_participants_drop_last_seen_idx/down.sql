CREATE INDEX IF NOT EXISTS media_room_participants_last_seen_idx
    ON media_room_participants (last_seen_at);
