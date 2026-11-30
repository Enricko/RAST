-- Remove unused QR device login table; keep TOTP 2FA and login challenges.
DROP INDEX IF EXISTS idx_qr_login_code;
DROP INDEX IF EXISTS idx_qr_login_expires;
DROP TABLE IF EXISTS qr_login_requests;
