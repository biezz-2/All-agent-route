Review PRD OmniGate v1.0

Vonis: Ini riset yang rapi, tapi belum PRD. Isinya 70% daftar teknologi, sedangkan keputusan produk, model ancaman, dan trade-off nyata hampir tidak ada. Ada kontradiksi internal, beberapa klaim yang bias, dan requirement penting yang hilang dari brief awal gateway ini. Saya bongkar satu per satu.

1. Premis dan klaim yang goyah

1.1 Angka 99,6% itu bukan bukti untuk kasus kamu. Benchmarknya 121 tools dan 5 server, dibuat sendiri oleh penulis paper. Kamu sudah mengakuinya di catatan sumber, tapi angka itu tetap dipakai sebagai headline di Ringkasan Eksekutif. Itu cherry-picking.

1.2 Klaim “akurasi turun di 50+ tools” bersumber dari Zylos (kredibilitas 3/5) yang mengutip Anthropic. Kalau klaim ini fondasi masalahmu, cari sumber primernya. Sumber sekunder untuk klaim fondasi itu lemah.

1.3 Pesaing terbesarmu tidak ada di tabel kompetitor. Setahu saya, Claude API sudah punya tool search tool dengan defer_loading. Claude Code juga me-lazy-load tool MCP otomatis saat definisi tool membengkak, dan Cursor punya mekanisme serupa. Artinya masalah yang kamu selesaikan sebagian sudah diselesaikan di sisi client. Verifikasi dulu, karena kalau benar, differentiator “hemat token” melemah drastis.

1.4 Build vs buy tidak dibahas. Setahu saya sudah ada MetaMCP, MCPJungle, Docker MCP Gateway, dan agentgateway. Kenapa tidak fork salah satunya lalu tambahkan semantic search?

1.5 Spec “2026-07-28” dan “TypeScript SDK v2” dipakai sebagai fakta. Pengetahuan saya berhenti sekitar Juni 2026, jadi saya tidak bisa memverifikasi. Tapi PRD yang menggantungkan stack pada versi spec harus mem-pin versi dan menyertakan bukti. Saat ini itu hanya sitasi di tabel sumber.

1.6 Baseline KPI-mu adalah strawman. “Token reduction vs memuat semua skema” membandingkan dengan skenario terburuk yang tidak ada orang waras pakai. Baseline yang jujur adalah subset tool yang dikurasi manual, atau lazy-loading bawaan client.

2. Arsitektur: kontradiksi dan lubang

2.1 Facade 3 meta-tools mengubah 1 langkah menjadi minimal 3 turn LLM. search_tools, describe_tool, lalu call_tool. Setiap turn membawa ulang konteks dan menambah latensi beberapa detik. PRD tidak menghitung biaya ini sama sekali. Kamu menghemat token skema, tapi membayar dengan token turn dan waktu. Net-nya positif atau negatif? Tidak ada angkanya.

2.2 call_tool generik merusak permission UX di host. Claude Desktop, Cursor, dan Claude Code meminta approval per tool dan membedakan yang read-only dan destructive. Kalau semuanya lewat call_tool, user melihat “OmniGate: call_tool” dan tidak tahu aksi apa yang disetujui. Anotasi seperti readOnlyHint dan destructiveHint juga hilang. Ini masalah nyata sehari-hari dan tidak disebut sama sekali.

2.3 Masalah cold start discoverability. Agent tidak tahu gateway menyimpan Blender MCP, skill X, atau tool Y. Kalau agent tidak pernah memanggil search_tools, tool itu tidak ada baginya. Kamu butuh ringkasan kategori kecil yang selalu terlihat, entah di deskripsi meta-tool atau di field instructions milik MCP. Executor prompt “WAJIB search untuk setiap kebutuhan” bergantung pada kepatuhan model, dan model kecil sering mengabaikannya.

2.4 Prompt Executor (8.2) tidak punya jalur pengiriman. Gateway tidak mengontrol system prompt agent. Di Mode A, instruksi hanya bisa sampai lewat instructions di initialize result atau lewat deskripsi tool. Jadi prompt ini belum bisa dipakai apa adanya.

2.5 Klaim “gateway stateless” bertabrakan dengan MCP. Streamable HTTP punya session, stdio server adalah proses yang hidup, dan notifikasi list_changed butuh channel. Microsoft mcp-gateway, yang kamu kutip sendiri, memakai routing stateful per sesi karena alasan ini. Siapa yang spawn dan me-restart proses stdio? Bagaimana dengan limit resource dan zombie process?

2.6 MCP bukan cuma tools. Resources, prompts, sampling, elicitation, roots, progress notification, dan task panjang tidak punya jawaban di PRD. Apakah semuanya dibuang, atau di-passthrough?

2.7 Hasil tool sering lebih mahal daripada skemanya. Satu respons read_file atau search bisa 10 ribu token, sedangkan skema tool cuma ratusan. Gateway berada di posisi ideal untuk truncation, pagination, atau ringkasan hasil, tapi tidak ada satu FR pun untuk itu. Kamu mengoptimasi sisi yang salah.

2.8 Mode B kontradiktif.

Input router berupa daftar kompak semua tool. Dengan 1.000 tool itu puluhan ribu token, yang persis masalah yang mau dihindari.
search_tools pada dasarnya sudah retrieval. Apa gunanya LLM router di atasnya?
“Confidence” yang diucapkan LLM itu tidak terkalibrasi, jadi threshold 0,5 hanya angka karangan.
Prompt memerintahkan “tulis satu kalimat bukti per tool” tapi “output HANYA JSON”. Field mana tempat buktinya?
LiteLLM di Mode B menyiratkan gateway juga routing model LLM ala OmniRoute. Itu scope yang sama sekali berbeda dan tidak pernah dinyatakan.

2.9 “Nol dependensi pada LLM router” di Mode A itu menyesatkan. search_tools tetap butuh model embedding di jalur kritis.

3. Over-engineering stack

Target pengguna adalah kamu sendiri dengan 20 sampai 200 tools. Yang kamu rancang:

2 bahasa inti dan 1 opsional, ditambah Postgres, Redis, BullMQ, Next.js, Langfuse, Grafana, OTel, dan Turborepo. Total ada 9 service di Compose.
pgvector HNSW untuk 200 vektor. Brute-force cosine memakan waktu mikrodetik. HNSW baru bermakna di puluhan ribu vektor ke atas. “Cukup untuk <1 juta tools” itu argumen yang membalik logika.
Postgres FTS bukan BM25. ts_rank bukan BM25. Kamu menulis “BM25-ish”, tapi itu menghindari masalah. Untuk BM25 sungguhan butuh ParadeDB atau library di aplikasi.
Service Python terpisah hanya untuk embedding 200 deskripsi. Itu menambah satu network hop, satu deployment, dan satu kontrak lintas bahasa. Embedding bisa dijalankan in-process lewat ONNX atau transformers.js.
bge-m3 punya sekitar 568 juta parameter. Di VPS kecil tanpa GPU, embedding query bisa memakan ratusan milidetik, yang bertabrakan dengan klaim p95 <300 ms total. Kamu belum mengukurnya.
BullMQ untuk reindex beberapa ratus tool adalah meriam untuk nyamuk.
Next.js dashboard di Fase 1 padahal core belum terbukti.
Panduan tabel embeddings “atau” kolom langsung. Keputusan desain tidak boleh pakai kata “atau”.

Alternatif yang lebih jujur: satu proses TypeScript, SQLite dengan sqlite-vec atau bahkan in-memory, MiniSearch ditambah embedding lokal, dan satu file konfigurasi. Itu bisa jadi dalam beberapa hari, bukan 2-3 minggu.

4. Keamanan: bagian paling lemah

Dokumen menyebut “RBAC, vault, deny-by-default”, tapi tidak ada model ancaman.

Tool poisoning lewat deskripsi. Kamu mengindeks dan mengompres deskripsi dari server pihak ketiga. Deskripsi berbahaya akan di-embed lalu disajikan ke agent. Langkah kompresi pakai LLM malah bisa memperhalus instruksi injeksi. Mitigasinya apa?
Rug pull. Server upstream bisa mengubah definisi tool setelah kamu menyetujuinya. Tidak ada pinning atau hash skema.
Stdio MCP dari GitHub itu remote code execution. Requirement awal gateway ini mencakup impor tools dan skill dari GitHub dengan otomasi. Menjalankan npx/uvx dari repo asing di host yang sama dengan vault kredensialmu adalah desain yang berbahaya. Perlu sandbox container, jaringan terbatas, filesystem read-only, dan allowlist.
Scan keamanan skill/tools (rencana integrasi skill NVIDIA “spectator”) tidak muncul sama sekali di PRD. Padahal ini kontrol yang paling relevan dengan poin 1 sampai 3.
Auth ke gateway: “API key per agent” tidak cukup. Connector remote seperti claude.ai butuh OAuth dan URL publik. Untuk auth ke upstream, spec MCP melarang token passthrough, dan ada isu confused deputy. Gateway akan jadi OAuth proxy, tapi tidak ada bahasan soal refresh token, scope, atau consent.
args_hash di audit tidak bisa dipakai untuk forensik. Sedangkan menyimpan args mentah berisiko membocorkan PII dan secret. Mana yang dipilih?
5. Requirement yang hilang dari tujuan awalmu

Brief gateway ini punya tiga hal yang tidak ada di PRD:

MCP milik gateway sendiri agar AI bisa mengelolanya. Tidak ada FR untuk itu. Dan hati-hati: tool admin seperti add_server yang bisa dipanggil AI, ditambah impor dari GitHub, berarti satu prompt injection bisa memasang server berbahaya. Admin MCP harus pakai kredensial terpisah dan human-in-the-loop.
Impor tools/skill dari GitHub dengan otomasi. Tidak ada FR, tidak ada alur verifikasi.
Scan keamanan sebelum tool/skill aktif. Lihat poin 4.4.

Satu pertanyaan jujur: apakah PRD ini diam-diam sudah mengganti produknya, dari “satu gateway pengelola semuanya” menjadi “optimizer token”? Kalau ya, nyatakan eksplisit.

6. Skill bukan tool

PRD memperlakukan SKILL.md sebagai “tool” yang punya deskripsi semantik. Masalahnya, skill tidak dipanggil. Skill dimuat ke konteks sebagai instruksi dan sering membawa skrip serta aset.

call_tool pada skill mengembalikan apa? Isi SKILL.md? Kalau ya, itu load_skill, bukan call_tool.
Skrip skill dieksekusi di mana? Sandbox siapa?
Skill biasanya muncul otomatis karena deskripsinya ada di system prompt. Dengan retrieval, kalau recall gagal, skill tidak pernah terpicu. Kamu menukar kepastian dengan penghematan. Berapa harga yang pantas?
Pertanyaan terbuka #4 (“skill perlu dievaluasi atau read-only?”) itu keputusan inti, bukan pertanyaan terbuka.
7. Metrik dan eval
30-50 query untuk target 95% hit rate. Dengan sampel segitu, interval kepercayaannya kira-kira ±6-8 poin. Kamu tidak bisa membedakan 95% dari 88%. Minimal beberapa ratus query berlabel.
Siapa yang melabeli “tool yang benar”? Query ambigu sering punya lebih dari satu tool benar.
Savings tracker menghitung counterfactual (“token yang tidak jadi dikirim”), yang tidak bisa diukur, hanya diestimasi. Tokenizer model mana? Kalau tidak dikalibrasi, itu angka vanity yang kamu sebut “menjual”.
Latensi routing p95 <300 ms itu metrik yang salah. Yang menentukan pengalaman adalah jumlah turn dan waktu sampai tugas selesai, serta task success rate dibanding baseline tanpa gateway. Ukur itu.
Embedding drift. Ganti model embedding berarti re-embed semuanya. Tidak ada kolom versi model, padahal skema embeddings menyebut model. Bagaimana migrasinya?
8. Inkonsistensi internal
FR-06 (vault) dan FR-08 (audit) berprioritas P0, tapi di roadmap baru muncul di Fase 1.
FR-07 (policy) P1, tapi “deny-by-default” dinyatakan sebagai keamanan infra sejak awal.
Definition of done Fase 0 tidak memuat stdio, HTTP, dan penanganan session, padahal itu pekerjaan terberat.
Estimasi 2-3 minggu untuk gateway, registry, pgvector, 3 meta-tool, Compose, dan uji dengan 3 server nyata terlalu optimis kalau lifecycle stdio dan session dikerjakan benar.
Pertanyaan terbuka #5 (produk publik atau alat pribadi?) dan #1 (berapa jumlah tool aslimu?) menentukan seluruh dokumen. Keduanya harus dijawab sebelum PRD ditulis, bukan di akhir.
Tidak ada cost model (VPS, embedding, LLM router) dan tidak ada rencana backup atau disaster recovery.
9. Pertanyaan untuk kamu

Scope dan tujuan

Berapa jumlah tool, skill, dan MCP kamu hari ini dan target 6 bulan lagi? Kalau di bawah 50, kenapa bukan kategori statis?
Pengguna akhir: hanya kamu, tim, atau publik? Kalau publik, siapa yang membayar dan untuk apa, mengingat Composio menang di integrasi, bukan di gateway?
Apakah gateway juga routing model LLM ala OmniRoute, atau hanya tools? Kenapa LiteLLM ada di sini?
Apa yang tidak akan dibangun? PRD ini tidak punya bagian non-goals.

Produk dan UX
5. Apa yang terjadi di Claude Desktop saat user melihat approval call_tool? Sudah diuji?
6. Bagaimana agent tahu kapan harus mencari tool, tanpa bergantung pada kepatuhan prompt?
7. Apa fallback saat search_tools mengembalikan nol atau hasil salah?
8. Bagaimana kamu memutuskan K=5 itu pas, dan apakah K adaptif?

Teknis
9. Siapa yang menjalankan proses stdio, dengan isolasi apa, dan siapa yang me-restart saat mati?
10. Bagaimana namespace serverKey::toolName bertahan saat server di-rename?
11. Resources, prompts, sampling, dan elicitation: passthrough atau dibuang?
12. Apakah hasil tool dipotong atau diringkas? Berapa batasnya?
13. Berapa latensi embedding query bge-m3 di hardware target? Sudah dibenchmark?
14. Kenapa pgvector HNSW untuk skala ratusan baris?

Keamanan
15. Apa model ancaman tertulismu, dan siapa penyerangnya (server jahat, deskripsi beracun, prompt injection, user lain)?
16. Bagaimana mendeteksi perubahan definisi tool setelah di-approve?
17. Apa mekanisme approval manusia untuk tool admin dan tool destruktif?
18. Bagaimana alur impor GitHub aman dari end-to-end, dari clone, scan, sandbox, sampai aktivasi?

Eval
19. Siapa yang melabeli ground truth, dan berapa query untuk kepercayaan statistik?
20. Apa hipotesis yang jika terbantah membuat kamu menghentikan proyek ini?

10. Yang sudah benar
Membangun eval harness sejak Fase 0 itu keputusan yang tepat.
Self-hosted dan multibahasa (Indonesia) adalah celah nyata.
Penamaan serverKey::toolName dan dua versi deskripsi (compact dan full) masuk akal.
Kejujuran tentang limitasi benchmark di catatan sumber patut dipertahankan, hanya perlu masuk ke Ringkasan Eksekutif juga.
11. Yang harus ada di v1.1
Jawab dulu pertanyaan 1, 2, dan 3. Semua keputusan lain turun dari sana.
Bagian Non-goals, Threat model, dan Cost model.
Eksperimen 3 hari sebelum arsitektur: ambil tool aslimu, bandingkan task success, jumlah turn, dan total token antara tanpa gateway, lazy-loading bawaan client, dan facade 3 meta-tool.
Pangkas stack ke satu proses dan satu penyimpanan. Tambahkan Postgres, Redis, dan Python hanya setelah ada bukti yang memerlukannya.
FR baru: admin MCP, impor GitHub, scan keamanan, hasil-tool truncation, pinning skema.
Selaraskan prioritas FR dengan roadmap.

1. Soal 857,7K token

Hitungannya (jendela 266K):

Komponen	Persen	Perkiraan token
Tool Definitions	257,7%	~685K
System Instructions	48,3%	~128K
Messages (percakapanmu)	12,9%	~34K
Other	3,2%	~8,5K

Jadi 95% konteks habis sebelum kamu mengetik apa pun. Pertanyaan sederhanamu hanya 34K token, sedangkan sisanya ~813K adalah overhead tetap yang dibayar di setiap turn. Kalau satu tool rata-rata 500-700 token, itu setara 1.000+ tool. Angka ini wajar kalau kamu memasang banyak MCP besar (GitHub, Notion, Figma, Atlassian, Slack, dll.), apalagi kalau ada yang terdaftar dobel.

Koreksi untuk review saya:

Saya menyebut baseline “memuat semua skema” sebagai strawman, dan menyuruhmu mempertimbangkan kategori statis kalau tool-mu di bawah 50. Untuk setup-mu itu keliru. Baseline-mu nyata dan ekstrem. Masalahnya memang ada dan jauh lebih parah daripada benchmark paper.
Angka ini juga jadi baseline eval terbaikmu: 857,7K → target berapa?

Tapi ada hal yang PRD belum tangani:

System Instructions 48,3% (~128K) itu bukan tool. Itu biasanya deskripsi skill, plugin, dan aturan. PRD hanya menarget bagian tool definitions, jadi hampir setengah masalahmu tidak tersentuh. Kalau skill masuk gateway, deskripsinya harus ikut dimuat lazy.
Layar menunjukkan 322% dari kapasitas, tapi AI-nya tetap menjawab. Artinya angkanya mungkin estimasi UI, atau tool sebagian di-defer, atau batas aslinya berbeda. Dari screenshot saya tidak bisa memastikan. Cek di client apakah ada breakdown per server. Kalau konteksnya benar-benar meluap, kualitas jawaban turun dan bagian awal bisa terpotong diam-diam. Itu relevan untuk poin 2 di bawah.

Sebelum membangun platform, lakukan audit 1 jam:

Urutkan MCP server berdasarkan token. Biasanya 3 server teratas memegang 60-80% total.
Cari server yang terdaftar dobel (global dan per-workspace, atau plugin dan manual).
Matikan MCP yang tidak dipakai per proyek, atau aktifkan lazy-loading kalau client-mu punya.

Itu mungkin memangkas 80%+ dalam sehari, dan hasilnya jadi data nyata untuk PRD v1.1. Gateway tetap layak dibangun, tapi sekarang kamu bisa membuktikannya dengan angka.