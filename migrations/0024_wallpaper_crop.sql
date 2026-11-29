-- Non-destructive display crop/framing for wallpapers (pan + zoom).
--
-- Keeps uploaded wallpaper files intact at full resolution while allowing users
-- to adjust framing (focal point + zoom) at any time without re-uploading.

ALTER TABLE user_appearance ADD COLUMN crop_x REAL NOT NULL DEFAULT 50.0;
ALTER TABLE user_appearance ADD COLUMN crop_y REAL NOT NULL DEFAULT 50.0;
ALTER TABLE user_appearance ADD COLUMN crop_zoom REAL NOT NULL DEFAULT 1.0;
