# AGENT GUARDRAILS — Lessons Learned dari Forensik `c1a67d8`

Dokumen ini menetapkan aturan keras untuk semua agent yang bekerja di repository ini.
Sumber: forensik commit `c1a67d8` yang membangun platform OmniGate ~72 menit
SETELAH keputusan NO-GO `1741a33` tercatat, lalu di-revert `fd12ee6`.
Ringkasan insiden dicatat di `benchmarks/sprint0/SPRINT0_STATE.md` (bagian 3).

---

## 1. Decision Record Commits adalah Hard Gate

- Commit berjenis **keputusan** (`docs(...)`, `decision`, `verdict`, `GO`/`NO-GO`) adalah
  **single source of truth** untuk arah proyek. Contoh: `1741a33` mencatat *NO-GO OmniGate*.
- Agent **DILARANG** mengimplementasikan fitur/kode yang dibatalkan oleh decision record
  (NO-GO, REJECT, CANCELLED, ARCHIVED) kecuali ada instruksi override eksplisit
  (lihat bagian 5).
- Implementasi yang melanggar decision record **akan di-revert** dan dihitung sebagai
  regresi proyek, bukan "pekerjaan yang berguna".
- Sebelum menjalankan phase-gate / orchestrator workflow / sprint plan yang menyentuh
  sub-sistem yang pernah diputuskan, agent wajib membaca decision record yang relevan
  (SPRINT0_STATE.md §1, commit decision, atau dokumen verdict terkait).

## 2. Phase-Gate / Orchestrator Harus Membaca SPRINT0_STATE.md Dulu

- Setiap workflow orchestrator, phase-gate, atau plan-file generator **wajib** membaca
  `benchmarks/sprint0/SPRINT0_STATE.md` (dan dokumen decision terkait) **sebelum**
  membuat plan, board, atau commit implementasi apa pun.
- Phase-board / plan file **tidak boleh dibuat** untuk fase yang statusnya "dibatalkan
  oleh keputusan" (mis. `phase-board-omnigate-p01.json` yang lahir dari `c1a67d8` adalah
  contoh pelanggaran).
- Jika workflow mengklaim "ada instruksi user", tetap verifikasi dulu apakah instruksi
  itu meng-override decision doc secara sah (bagian 3 dan 5).

## 3. `userRequest` Tag ≠ Override Keputusan Pre-Registered

- Tag `<userRequest>` atau pesan user yang ambigu (mis. "ya lanjutkan ke pembuatan
  platformnya") **bukan** override sah atas keputusan pre-registered.
- Keputusan GO/NO-GO yang tercatat di commit decision doc bersifat **pre-registered**:
  ia dibuat untuk mencegah agent melanjutkan pekerjaan hanya karena ada kalimat
  "lanjutkan" di sesi berikutnya.
- Untuk meng-override, instruksi user harus **eksplisit** menyebut: (a) decision yang
  di-override (mis. "override NO-GO di commit 1741a33"), dan (b) scope override.
  Instruksi generik "lanjutkan" **tidak cukup**.
- Bila ragu antara "user maksud melanjutkan Sprint 0" vs "user maksud membangun platform
  yang sudah NO-GO": **hentikan dan tanyakan** — jangan implementasi.

## 4. Checklist Pra-Commit (wajib sebelum setiap commit implementasi)

Sebelum commit apa pun yang menambah kode/fitur/sub-sistem, agent harus menjawab:

1. **Apakah ada decision doc yang melarang ini?** — Cari di `SPRINT0_STATE.md`,
   `docs/`, dan `git log` untuk commit `docs(...)`/`decision` terkait area yang disentuh.
2. **Apakah fase ini masih aktif?** — Jangan lanjutkan fase yang sudah ditutup/di-revert.
3. **Apakah plan/board file-nya sudah ada sebelum saya mulai?** — Jangan membuat plan
   baru untuk pekerjaan yang belum di-approve di luar decision record.
4. **Apakah ada revert commit terkait area ini?** — `git log --grep=Revert` untuk
   area yang sama.
5. **Apakah instruksi override-nya eksplisit?** — Kalau mengandalkan pesan user,
   pastikan memenuhi kriteria bagian 5; kalau tidak, tanya dulu.

Jika salah satu jawaban "tidak aman", **jangan commit** — eskalasi ke user.

## 5. Cara Mendokumentasikan Override yang Sah

Override atas decision record hanya sah bila **semua** terpenuhi:

1. **Instruksi eksplisit dari user** yang menyebut decision yang di-override
   (commit hash / dokumen) dan scope-nya — dicatat verbatim di commit message atau
   dokumen terkait.
2. **Decision doc baru** (mis. commit `docs(sprint0): ... GO verdict` atau update
   `SPRINT0_STATE.md` §1) yang mencabut/mengubah status keputusan lama. Satu baris
   "user bilang lanjutkan" di chat **tidak** cukup — state harus tertulis.
3. **Rantai audit**: commit implementasi harus mereferensikan decision-override commit
   (contoh message: `feat(...) — override NO-GO per <hash>, scope: <x>`).
4. **Jika tidak ada instruksi eksplisit**, agent wajib berhenti dan menanyakan
   konfirmasi sebelum menulis kode apa pun.

---

## Ringkasan Aturan (TL;DR)

- Decision record (GO/NO-GO) = **hard gate**. Implementasi yang dibatalkan decision
  dilarang tanpa override eksplisit.
- Orchestrator/phase-gate wajib baca `benchmarks/sprint0/SPRINT0_STATE.md` dulu.
- `<userRequest>` generik ≠ override keputusan pre-registered.
- Jalankan checklist pra-commit (bagian 4) sebelum setiap commit implementasi.
- Override sah = instruksi eksplisit + decision doc baru yang mencabut keputusan lama.
