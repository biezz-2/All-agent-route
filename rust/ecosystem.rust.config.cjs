// PM2 ecosystem — OmniGate Rust Server (production via Cloudflare Tunnel).
// Build release dengan dukungan HTTPS upstream terlebih dahulu:
//   nice -n 19 ionice -c3 cargo build --release --features https-upstream --manifest-path rust/app/Cargo.toml
// Lalu jalankan (gantikan daemon Node.js di port 8640, atau uji di port lain dulu):
//   pm2 start rust/ecosystem.rust.config.cjs && pm2 save
module.exports = {
  apps: [
    {
      name: 'omnigate-rust',
      script: '/home/biezz/Documents/Project/coding/All-Agent-Route-wt/rust/app/target/release/index',
      interpreter: 'none',
      cwd: '/home/biezz/Documents/Project/coding/All-Agent-Route-wt',
      env: {
        OMNIGATE_TRANSPORT: 'http',
        OMNIGATE_HOST: '0.0.0.0',
        OMNIGATE_PORT: '8640',
        OMNIGATE_PUBLIC_URL: 'https://aimcp.biezz.my.id',
        OMNIGATE_ALLOWED_HOSTS: 'allagentroute.biezz.my.id,mcp.biezz.my.id,aimcp.biezz.my.id,192.168.101.39',
        OMNIGATE_ALLOWED_ORIGINS: 'https://allagentroute.biezz.my.id,https://mcp.biezz.my.id',
        OMNIGATE_OAUTH_ADMIN_CLIENTS: 'ai-studio',
        OMNIGATE_OAUTH_DCR: 'true',
        OMNIGATE_MCP_SESSION_IDLE_MS: '7200000',
        OMNIGATE_MCP_MAX_SESSIONS: '1000',
      },
      max_memory_restart: '256M',
      restart_delay: 3000,
      max_restarts: 10,
      out_file: '/home/biezz/.omnigate/pm2-rust-out.log',
      error_file: '/home/biezz/.omnigate/pm2-rust-err.log',
      merge_logs: true,
      time: true,
    },
  ],
};
