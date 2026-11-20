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
        OMNIGATE_ALLOWED_HOSTS: 'allagentroute.biezz.my.id,mcp.biezz.my.id',
        OMNIGATE_ALLOWED_ORIGINS: 'https://allagentroute.biezz.my.id,https://mcp.biezz.my.id',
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
