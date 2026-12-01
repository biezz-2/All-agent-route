// PM2 ecosystem — OmniGate HTTP daemon (production).
// Jalankan: pm2 start ecosystem.config.cjs && pm2 save
// Mode http: SATU daemon bersama untuk semua klien MCP (stdio tetap tersedia
// via `node dist/index.js` tanpa env untuk klien yang spawn sendiri).
module.exports = {
  apps: [
    {
      name: 'omnigate',
      script: 'dist/index.js',
      cwd: '/home/biezz/Documents/Project/coding/All-Agent-Route',
      env: {
        OMNIGATE_TRANSPORT: 'http',
        OMNIGATE_HOST: '0.0.0.0',
        OMNIGATE_PORT: '8640',
        OMNIGATE_PUBLIC_URL: 'https://aimcp.biezz.my.id',
        OMNIGATE_ALLOWED_HOSTS: 'allagentroute.biezz.my.id,mcp.biezz.my.id,aimcp.biezz.my.id,192.168.101.39',
        OMNIGATE_ALLOWED_ORIGINS: 'https://allagentroute.biezz.my.id,https://mcp.biezz.my.id',
        // Static OAuth client untuk Google AI Studio (manual OAuth).
        // Static client bersifat operator-managed: redirect_uri fleksibel,
        // jadi App URL AI Studio (ais-dev-*.run.app) diizinkan tanpa
        // registrasi eksplisit per-path.
        // Klien OAuth di daftar ini mendapat permission ADMIN AGENT secara
        // default (admin terbatas: tier-2 destructive & mutasi server-ops
        // tetap dibatasi via client_grants + guard oauth:*).
        OMNIGATE_OAUTH_ADMIN_CLIENTS: 'ai-studio',
        // DCR (RFC 7591) ON agar ChatGPT connector bisa registrasi klien.
        // Tetap aman: /authorize wajib consent sesi dashboard admin, jadi
        // orang luar hanya bisa membuat client_id, tidak bisa dapat token.
        OMNIGATE_OAUTH_DCR: 'true',
        // Sesi MCP idle TTL 2 jam (default 30 mnt) — agent yang berpikir
        // lama antar tool call tidak diputus reaper terlalu cepat.
        OMNIGATE_MCP_SESSION_IDLE_MS: '7200000',
        // Cap session MCP dinaikkan ke 1000; session di-reset harian
        // via cron `pm2 restart omnigate` (lihat crontab).
        OMNIGATE_MCP_MAX_SESSIONS: '1000',
        NODE_ENV: 'production',
      },
      max_memory_restart: '600M',
      restart_delay: 3000,
      max_restarts: 10,
      out_file: '/home/biezz/.omnigate/pm2-out.log',
      error_file: '/home/biezz/.omnigate/pm2-err.log',
      merge_logs: true,
      time: true,
    },
  ],
};
