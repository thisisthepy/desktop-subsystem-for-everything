<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logo DSX">

# Desktop Subsystem for Everything

**Aplikasi dari sistem operasi lain sebagai jendela desktop sungguhan: OS tamu asli, tanpa VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · **Bahasa Indonesia** · [Türkçe](README_tr.md)

</div>

> DSX adalah proyek sumber terbuka yang independen. DSX tidak berafiliasi dengan, tidak
> didukung oleh, dan tidak disponsori oleh Microsoft, Apple, Canonical, maupun Linux
> Foundation. Lihat [Merek dagang](#merek-dagang).

## Apa itu DSX

DSX menjalankan aplikasi dari sistem operasi lain di desktop Anda, masing-masing di jendela host
sendiri, dengan kernel asli dan pustaka asli sistem itu di bawahnya. Posisinya berada di antara
hypervisor dan lapisan kompatibilitas: DSX bukan mesin virtual, dan tidak mengimplementasikan
ulang sistem tamu seperti yang dilakukan Wine.

**Status.** DSX berada pada pra-rilis pertamanya,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL menjalankan aplikasi Linux. DSW dan DSG belum menjalankan aplikasi apa pun: penginstalnya
tersedia untuk dilihat-lihat, dan `dsw-kernel` serta `dsg-kernel` memulai kernelnya di terminal.

**DSA 2.0 telah hadir.** Versi ini memakai arsitektur baru tanpa mesin virtual: aplikasi berjalan sebagai proses host biasa di atas kernel Linux asli dan memakai memori, berkas, dan perangkat host. Makalah tentang arsitekturnya akan diterbitkan di arXiv.

## Sistem tamu

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logo DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Distribusi&nbsp;Linux,&nbsp;bawaannya&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logo DSW"><br><b>DSW</b><br>Windmill<br><sub>menjalankan&nbsp;aplikasi&nbsp;yang&nbsp;dibuat&nbsp;untuk&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logo DSG"><br><b>DSG</b><br>Galápagos<br><sub>menjalankan&nbsp;aplikasi&nbsp;yang&nbsp;dibuat&nbsp;untuk&nbsp;macOS&nbsp;dan&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Build yang ada sekarang ditujukan untuk Windows, macOS, dan Linux. Android dan WASM (peramban web) adalah host yang direncanakan, dan belum ada build untuknya.

- **Windmill**: bilah kincir angin berbentuk seperti bingkai jendela, dan bilah itu berputar:
  aplikasi Windows berjalan di sistem lain.
- **Galápagos**: sisi kernel macOS disebut Darwin, dari nama Charles Darwin, dan Galápagos
  adalah kepulauan tempat ia mengamati evolusi. Seperti pulau-pulau yang terpisah, setiap
  aplikasi berjalan di kompartemennya sendiri.

Aplikasi Android berjalan di proyek saudaranya,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Jika sistem tamu dan host adalah sistem yang sama, produknya adalah sandbox, dan nama
aplikasinya diikuti ` (Sandbox)`.

## Arsitektur

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Arsitektur DSX: proses tamu di dalam kompartemen isolasi, kernel asli sebagai satu proses host, perangkat dipakai melalui API milik host di balik HAL" width="860">
</p>

## Apa yang membuatnya berbeda

- **Kernel asli berjalan sebagai satu proses host.** Untuk Linux, hanya `arch/` milik kernel
  yang baru; semua yang di atasnya adalah kernel asli. DSG menjalankan XNU asli. Cara DSW
  menjalankan Windows masih diputuskan.
- **Setiap proses tamu adalah proses host dengan kompartemen isolasi.** Fitur virtualisasi CPU
  menangkap setiap panggilan sistem dari kode aplikasi yang tidak diubah dan menyerahkannya ke
  proses kernel. Kompartemen itu tidak berisi kernel, jadi tidak ada VM yang perlu di-boot.
- **Memorinya milik host.** Tidak ada memori VM tetap, tidak ada cadangan saat boot, dan tidak
  ada cache berkas kedua: memori aplikasi adalah memori proses host biasa, host mengompresi dan
  memangkasnya, dan task manager menampilkan setiap proses tamu.
- **Perangkat bekerja seperti untuk program host mana pun.** Proses kernel memanggil API milik
  host di balik HAL, jadi tidak ada yang perlu diteruskan dan tidak ada perangkat keras virtual.
  Perangkat dibuka di host saat aplikasi tamu membukanya dan dilepas saat aplikasi menutupnya,
  dan aplikasi host berbagi perangkat itu seperti mereka berbagi satu sama lain. Grafis menuju
  Vulkan milik host, berkas dibaca tanpa 9p atau SMB, dan jaringan memakai soket host.
- **Jendela tamu mempertahankan tampilannya sendiri dan mendapat fitur jendela host**, seperti
  tata letak snap, menu jendela, dan pratinjau di taskbar. Desktop tamu juga dapat muncul
  sebagai layar kedua.

## Dukungan versi

### DSL

DSL membawa kernelnya sendiri dan menjalankan ruang pengguna sebuah distribusi di atasnya.
Distribusi bawaan, Ubuntu, didukung mulai 24.04 LTS, dan Debian serta Fedora dapat ditambahkan.
Sebuah versi keluar dari daftar ketika penerbitnya mengakhiri dukungan standarnya. Distribusi
yang hadir sebagai berkas `.wsl` diinstal dengan `dsl install --from-file <file>`.

Lingkungan desktop (DE) ditambahkan ke distribusi yang sudah terinstal: GNOME, KDE Plasma, Zorin OS
Core, dan Wild OS (beta). `dsl desktop <distribution>` menampilkan daftarnya. Semuanya berjalan di atas
kernel distribusi tersebut, jadi menambahkan satu tidak memulai kernel kedua. Zorin OS Core dan Wild
OS ditujukan untuk PC x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL mendukung Ubuntu 24.04 LTS dan 26.04 LTS, Debian 13, dan Fedora Linux 45" width="860">
</p>

### DSW

DSW memilih build Windows yang dijalankannya, dan tidak mengubah satu pun berkasnya.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW mendukung versi 26H2" width="860">
</p>

DSW tidak menyertakan Windows. Anda mengunduhnya dari Microsoft melalui DSW, dan lisensi serta aktivasi Windows adalah milik Anda.

### DSG

DSG menambal XNU pada satu rilis yang ditetapkan dan menjalankan ruang pengguna macOS yang sesuai.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG mendukung macOS 27" width="860">
</p>

## Berkontribusi

DSX masih muda dan masih distabilkan, jadi setiap laporan membantu, baik Anda sudah punya perbaikannya maupun belum.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Buka issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Gabung ke Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Menemukan bug atau punya ide?** [Buka issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Ceritakan apa yang Anda lakukan dan apa yang terjadi, beserta subsistemnya (DSL, DSW, atau
  DSG), sistem host Anda dan versinya, serta versi sistem tamu.
- **Tandai penanggung jawabnya.** Saat melaporkan bug, sebut orang yang menangani bagian tersebut:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Ingin bertanya dulu atau sekadar berdiskusi?** Datanglah ke
  [Discord](https://discord.gg/MtpQnR4eQQ). Pertanyaan, apa yang sedang Anda coba
  jalankan, dan masukan awal semuanya diterima di sana.
- **Mengirim perubahan?** Pekerjaan dilakukan di branch `develop`; rilis disiapkan di
  `preview`, dan `main` menampilkan kode yang diterbitkan.
  Buka pull request perbaikan bug ke `preview` dan fitur baru ke `develop`, dengan satu perubahan logis per commit dan satu pengujian
  untuk setiap perubahan perilaku. Kode protokol yang dihasilkan tidak pernah diedit secara
  manual. Mohon jangan gunakan tanda pisah panjang (em dash) dalam teks: pemeriksaan
  repositori akan menolaknya.
- **Cara kami bekerja.** Kami memakai tiga praktik bersama-sama:
  - **SDD (Spec Driven Development)**: kebutuhan ditulis dan disepakati sebelum kode.
  - **TDD (Test Driven Development)**: tes yang gagal ditulis lebih dulu, lalu perubahan membuatnya lulus.
  - **NDD (No-Drift Development)**: branch fitur langsung digabungkan ke `develop`, dan yang masih kurang diperbaiki di branch baru. Hanya branch yang akan merusak pekerjaan lain yang tetap terbuka, dan branch itu terus menggabungkan `develop` ke dalamnya.

## Lisensi

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Setiap komponen pihak ketiga tetap memakai lisensinya sendiri.

Di host Windows, berkas sistem tamu di `\\dsx` ditampilkan melalui WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Merek dagang

Linux adalah merek dagang terdaftar milik Linus Torvalds di AS dan negara lain. Microsoft dan
Windows adalah merek dagang grup perusahaan Microsoft. Apple, macOS, dan iOS adalah merek dagang
Apple Inc., terdaftar di AS dan negara lain. iOS adalah merek dagang atau merek dagang terdaftar
milik Cisco di AS dan negara lain dan digunakan berdasarkan lisensi. Ubuntu adalah merek dagang
terdaftar milik Canonical Ltd. Android adalah merek dagang Google LLC. DSX tidak berafiliasi
dengan, tidak didukung oleh, dan tidak disponsori oleh satu pun dari mereka.

## Riwayat bintang

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Riwayat bintang thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
