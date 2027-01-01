<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX のロゴ">

# Desktop Subsystem for Everything

**ほかのオペレーティング システムのアプリを本物のデスクトップ ウィンドウとして: 本物のゲスト OS、VM なし。**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · **日本語** · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX は独立したオープンソース プロジェクトです。
> Microsoft、Apple、Canonical、Linux Foundation とは提携しておらず、これらによる承認や後援も受けていません。
> [商標](#商標) を参照してください。

## 概要

DSX は、ほかのオペレーティング システムのアプリを、それぞれ専用のホスト ウィンドウでデスクトップに表示して実行します。
その下では、そのシステムの本物のカーネルと本物のライブラリが動いています。
DSX はハイパーバイザーと互換レイヤーの中間に位置します。仮想マシンではなく、Wine のようにゲストを再実装することもありません。

**現在の状況。** DSX は最初のプレリリース [v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1) の段階です。
DSL は Linux アプリを実行します。
DSW と DSG はまだアプリを実行できません。インストーラーは内容を確認するためのもので、`dsw-kernel` と `dsg-kernel` はそれぞれのカーネルをターミナルで起動します。

**DSA 2.0 が登場しました。** 仮想マシンを使わない新しいアーキテクチャを採用しました。アプリは本物の Linux カーネルの上で通常のホストプロセスとして動作し、ホストのメモリ、ファイル、デバイスをそのまま使います。アーキテクチャに関する論文は arXiv で公開予定です。

## ゲスト

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL のロゴ"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;ディストリビューション、&nbsp;既定は&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW のロゴ"><br><b>DSW</b><br>Windmill<br><sub>Microsoft&nbsp;Windows&nbsp;向けの&nbsp;アプリを実行</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG のロゴ"><br><b>DSG</b><br>Galápagos<br><sub>macOS&nbsp;と&nbsp;iOS&nbsp;向けの&nbsp;アプリを実行</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>ホスト:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>ホスト:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>ホスト:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

現在のビルドは Windows、macOS、Linux 向けです。Android と WASM (Web ブラウザー) は対応を予定しているホストで、ビルドはまだありません。

- **Windmill**: 風車の羽根は窓枠のような形をしていて、回ります。Windows のアプリが別のシステムで動くことを表します。
- **Galápagos**: macOS のカーネル側は、チャールズ・ダーウィンにちなんで Darwin と呼ばれます。ガラパゴスは、ダーウィンが進化を観察した島々です。離れた島々のように、アプリはそれぞれ専用の隔離区画で動きます。

Android アプリは姉妹プロジェクトの [Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android) で動きます。
ゲストとホストが同じシステムの場合、製品はサンドボックスになり、そのアプリの名前の後ろには ` (Sandbox)` が付きます。

## アーキテクチャ

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX のアーキテクチャ: 隔離区画の中のゲスト プロセス、1 つのホスト プロセスとして動く本物のカーネル、HAL の後ろでホスト自身の API を通して使うデバイス" width="860">
</p>

## 何が違うのか

- **本物のカーネルが 1 つのホスト プロセスとして動きます。** Linux では、新しいのはカーネルの `arch/` だけで、その上はすべて本物のカーネルです。DSG は本物の XNU を動かします。DSW が Windows をどう動かすかは、まだ検討中です。
- **ゲストのプロセスはそれぞれ、隔離区画を持つホストのプロセスです。** CPU の仮想化機能が、変更を加えていないアプリ コードのシステム コールをすべて捕捉し、カーネル プロセスに渡します。隔離区画にはカーネルがないので、起動する VM はありません。
- **メモリはホストのものです。** 固定の VM メモリも、起動時の予約も、2 つ目のファイル キャッシュもありません。アプリのメモリは通常のホスト プロセスのメモリで、ホストが圧縮や削減を行い、タスク マネージャーにはゲストのプロセスがそれぞれ表示されます。
- **デバイスは、どのホスト プログラムとも同じように使えます。** カーネル プロセスが HAL の後ろでホスト自身の API を呼び出すので、デバイスを受け渡す手順も仮想ハードウェアもありません。ゲストのアプリがデバイスを開くとホストで開かれ、アプリが閉じると解放されます。ホストのアプリとは、ホストのアプリ同士と同じように共有します。グラフィックスはホストの Vulkan に渡り、ファイルは 9p や SMB を使わずに読み、ネットワークはホストのソケットを使います。
- **ゲストのウィンドウは独自の見た目を保ちながら、ホストのウィンドウ機能を得ます。** たとえばスナップ レイアウト、ウィンドウ メニュー、タスクバーのプレビューです。ゲストのデスクトップを 2 つ目の画面として表示することもできます。

## 対応バージョン

### DSL

DSL は独自のカーネルを同梱し、その上でディストリビューションのユーザー空間を動かします。
既定のディストリビューションである Ubuntu は 24.04 LTS 以降に対応し、Debian と Fedora を追加できます。
提供元の標準サポートが終了したバージョンは一覧から外れます。
`.wsl` ファイルとして提供されるディストリビューションは `dsl install --from-file <file>` でインストールします。

デスクトップ環境 (DE) は、インストール済みのディストリビューションに追加します: GNOME、KDE Plasma、Zorin OS Core、Wild OS (ベータ版) です。
`dsl desktop <distribution>` で一覧を表示できます。
どれもそのディストリビューションのカーネル上で動くため、追加しても 2 つ目のカーネルは起動しません。
Zorin OS Core と Wild OS は x86_64 の PC 向けです。

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL は Ubuntu 24.04 LTS と 26.04 LTS、Debian 13、Fedora Linux 45 に対応します" width="860">
</p>

### DSW

DSW は実行する Windows のビルドを選び、そのファイルは一切変更しません。

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW はバージョン 26H2 に対応します" width="860">
</p>

DSW は Windows を同梱しません。Windows は DSW を通じて Microsoft からダウンロードします。Windows のライセンスとライセンス認証はユーザーのものです。

### DSG

DSG は固定した 1 つのリリースの XNU にパッチを適用し、それに対応する macOS のユーザー空間を動かします。

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG は macOS 27 に対応します" width="860">
</p>

## コントリビュート

DSX はまだ若く、安定化を進めている段階です。
修正案があってもなくても、どんな報告も役に立ちます。

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="issue を作成" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Discord に参加" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **バグを見つけた、またはアイデアがある場合。** [issue を作成](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new) してください。
  行った操作と起きたことを、サブシステム (DSL、DSW、DSG)、ホスト システムとそのバージョン、ゲストのバージョンとともに書いてください。
- **担当者をタグ付けしてください。** バグを報告するときは、該当する部分の担当者をメンションしてください: [@b-re-w](https://github.com/b-re-w) (DSX Core、DSA)、[@sung0911](https://github.com/sung0911) (DSA)、[@nrono](https://github.com/nrono) (DSW)、[@jookite](https://github.com/jookite) (DSG)。
- **まず質問したい、または話し合いたい場合。** [Discord](https://discord.gg/MtpQnR4eQQ) に来てください。
  質問、動かそうとしているもの、早い段階でのフィードバックなど、何でも歓迎します。
- **変更を送る場合。** 作業は `develop` ブランチで行われ、リリースは `preview` で準備され、`main` は公開されたコードを示します。
  バグ修正のプル リクエストは `preview` に、新機能は `develop` に向けて作成し、コミットごとに 1 つの論理的な変更にして、動作を変えるたびにテストを付けてください。
  生成されたプロトコルのコードは、手で編集しません。
  テキストには em ダッシュを使わないでください。リポジトリのチェックで拒否されます。
- **開発の進め方。** 次の 3 つの手法を組み合わせています。
  - **SDD (Spec Driven Development)**: コードより先に要件を書き、合意します。
  - **TDD (Test Driven Development)**: 失敗するテストを先に書き、変更によって通します。
  - **NDD (No-Drift Development)**: 機能ブランチはすぐに `develop` へマージし、足りない部分は新しいブランチで直します。ほかの作業を壊すブランチだけを開いたままにし、その間も `develop` を取り込み続けます。

## ライセンス

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)。
各サードパーティ コンポーネントは、それぞれ独自のライセンスに従います。

Windows ホストでは、`\\dsx` にあるゲストのファイルは WinFsp を通じて表示されます:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## 商標

Linux は米国およびその他の国における Linus Torvalds の登録商標です。
Microsoft と Windows は Microsoft グループ企業の商標です。
Apple、macOS、iOS は米国およびその他の国で登録された Apple Inc. の商標です。
iOS は米国およびその他の国における Cisco の商標または登録商標であり、ライセンスに基づいて使用されています。
Ubuntu は Canonical Ltd. の登録商標です。
Android は Google LLC の商標です。
DSX はこれらのいずれとも提携しておらず、承認や後援も受けていません。

## スター履歴

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-everything のスター履歴" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
