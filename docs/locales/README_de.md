<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX-Logo">

# Desktop Subsystem for Everything

**Apps anderer Betriebssysteme als echte Desktop-Fenster: echte Gastsysteme, keine VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · **Deutsch** · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX ist ein unabhängiges Open-Source-Projekt. Es steht in keiner Verbindung zu Microsoft,
> Apple, Canonical oder der Linux Foundation und wird von ihnen weder unterstützt noch
> gesponsert. Siehe [Marken](#marken).

## Was DSX ist

DSX führt die Apps eines anderen Betriebssystems auf Ihrem Desktop aus, jede in einem eigenen
Host-Fenster, mit dem echten Kernel und den echten Bibliotheken dieses Systems darunter. Es
liegt zwischen einem Hypervisor und einer Kompatibilitätsschicht: Es ist keine virtuelle
Maschine, und es implementiert das Gastsystem nicht neu, wie Wine es tut.

**Status.** DSX ist bei seiner ersten Vorabversion,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL führt Linux-Apps aus. DSW und DSG führen noch keine App aus: Ihre Installationsprogramme
sind zum Ansehen da, und `dsw-kernel` und `dsg-kernel` starten ihre Kernel in einem Terminal.

**DSA 2.0 ist da.** Es hat eine neue Architektur ohne virtuelle Maschine: Apps laufen als gewöhnliche Host-Prozesse auf dem echten Linux-Kernel und nutzen Speicher, Dateien und Geräte des Hosts. Das Paper zur Architektur wird auf arXiv veröffentlicht.

## Gastsysteme

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL-Logo"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux-Distributionen,&nbsp;standardmäßig&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW-Logo"><br><b>DSW</b><br>Windmill<br><sub>führt&nbsp;für&nbsp;Microsoft&nbsp;Windows&nbsp;gebaute&nbsp;Apps&nbsp;aus</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG-Logo"><br><b>DSG</b><br>Galápagos<br><sub>führt&nbsp;für&nbsp;macOS&nbsp;und&nbsp;iOS&nbsp;gebaute&nbsp;Apps&nbsp;aus</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>Hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>Hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>Hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Die heutigen Builds sind für Windows, macOS und Linux. Android und WASM (ein Webbrowser) sind geplante Hosts, für die es noch keinen Build gibt.

- **Windmill**: Die Flügel einer Windmühle sind wie Fensterrahmen geformt, und sie drehen sich:
  Windows-Apps laufen auf einem anderen System.
- **Galápagos**: Der Kernel-Teil von macOS heißt Darwin, nach Charles Darwin, und die Galápagos
  sind die Inseln, auf denen er die Evolution beobachtete. Wie getrennte Inseln läuft jede App
  in ihrem eigenen Abteil.

Android-Apps laufen im Schwesterprojekt,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Wenn Gast und Host dasselbe System sind, ist das Produkt eine Sandbox, und seine Apps tragen
` (Sandbox)` hinter ihrem Namen.

## Architektur

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX-Architektur: Gastprozesse in Isolationsabteilen, der echte Kernel als ein Host-Prozess, Geräte über die eigenen APIs des Hosts hinter der HAL" width="860">
</p>

## Was es anders macht

- **Der echte Kernel läuft als ein Host-Prozess.** Bei Linux ist nur `arch/` des Kernels neu;
  alles darüber ist der echte Kernel. DSG führt den echten XNU aus. Wie DSW Windows ausführt,
  wird noch entschieden.
- **Jeder Gastprozess ist ein Host-Prozess mit einem Isolationsabteil.** Die
  Virtualisierungsfunktion der CPU fängt jeden Systemaufruf von unverändertem App-Code ab und
  übergibt ihn dem Kernel-Prozess. Das Abteil enthält keinen Kernel, also gibt es keine VM, die
  booten müsste.
- **Der Speicher gehört dem Host.** Kein fester VM-Speicher, keine Reservierung beim Booten und
  kein zweiter Datei-Cache: App-Speicher ist gewöhnlicher Speicher von Host-Prozessen, der Host
  komprimiert und verkleinert ihn, und der Task-Manager zeigt jeden Gastprozess.
- **Geräte funktionieren wie für jedes Host-Programm.** Der Kernel-Prozess ruft hinter der HAL
  die eigenen APIs des Hosts auf, also gibt es nichts durchzureichen und keine virtuelle
  Hardware. Ein Gerät wird auf dem Host geöffnet, wenn eine Gast-App es öffnet, und
  freigegeben, wenn die App es schließt, und Host-Apps teilen es sich so, wie sie es
  untereinander teilen. Grafik geht an das Vulkan des Hosts, Dateien werden ohne 9p oder SMB
  gelesen, und das Netzwerk nutzt Host-Sockets.
- **Gastfenster behalten ihr eigenes Aussehen und erhalten die Fensterfunktionen des Hosts**,
  etwa Snap-Layouts, das Fenstermenü und Vorschauen in der Taskleiste. Der Gast-Desktop kann
  auch als zweiter Bildschirm erscheinen.

## Unterstützte Versionen

### DSL

DSL bringt einen eigenen Kernel mit und führt darauf den Userspace einer Distribution aus. Die
Standarddistribution Ubuntu wird ab 24.04 LTS unterstützt, und Debian und Fedora lassen sich
hinzufügen. Eine Version verlässt die Liste, wenn ihr Herausgeber den Standardsupport beendet.
Eine Distribution, die als `.wsl`-Datei vorliegt, wird mit `dsl install --from-file <file>`
installiert.

Desktop-Umgebungen (DEs) werden einer installierten Distribution hinzugefügt: GNOME, KDE Plasma,
Zorin OS Core und Wild OS (Beta). `dsl desktop <distribution>` listet sie auf. Sie alle laufen auf dem
Kernel dieser Distribution, daher startet das Hinzufügen keinen zweiten Kernel. Zorin OS Core und
Wild OS sind für x86_64-PCs.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL unterstützt Ubuntu 24.04 LTS und 26.04 LTS, Debian 13 und Fedora Linux 45" width="860">
</p>

### DSW

DSW wählt den Windows-Build aus, den es ausführt, und ändert keine seiner Dateien.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW unterstützt Version 26H2" width="860">
</p>

DSW liefert kein Windows mit. Sie laden es über DSW von Microsoft herunter, und die Windows-Lizenz und die Aktivierung gehören Ihnen.

### DSG

DSG patcht XNU auf einem festgelegten Release-Stand und führt den passenden macOS-Userspace aus.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG unterstützt macOS 27" width="860">
</p>

## Mitwirken

DSX ist jung und wird noch stabilisiert, daher hilft jede Meldung, ob Sie nun schon eine Lösung zur Hand haben oder nicht.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Issue eröffnen" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Dem Discord beitreten" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Einen Fehler gefunden oder eine Idee?** [Eröffnen Sie ein Issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Beschreiben Sie, was Sie getan haben und was passiert ist, mit dem Subsystem (DSL, DSW oder
  DSG), Ihrem Host-System und dessen Version sowie der Gastversion.
- **Zuständige Person erwähnen.** Erwähnen Sie in einem Fehlerbericht die Person, die für den Teil zuständig ist:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Möchten Sie zuerst fragen oder es einfach besprechen?** Kommen Sie in den
  [Discord](https://discord.gg/MtpQnR4eQQ). Fragen, was Sie zum Laufen bringen möchten, und
  frühes Feedback sind dort willkommen.
- **Möchten Sie eine Änderung einsenden?** Die Arbeit findet auf dem Branch `develop` statt;
  Releases werden auf `preview` vorbereitet, und `main` zeigt den veröffentlichten Code.
  Öffnen Sie Fehlerbehebungen gegen `preview` und neue Funktionen gegen `develop`, mit einer logischen Änderung pro Commit und einem Test für jede Verhaltensänderung. Generierter
  Protokollcode wird nie von Hand bearbeitet. Bitte verwenden Sie in Texten keine Geviertstriche
  (em dashes): Eine Prüfung des Repositorys weist sie zurück.
- **So arbeiten wir.** Wir verwenden drei Methoden zusammen:
  - **SDD (Spec Driven Development)**: Die Anforderung wird vor dem Code aufgeschrieben und abgestimmt.
  - **TDD (Test Driven Development)**: Zuerst kommt ein fehlschlagender Test, dann die Änderung, die ihn bestehen lässt.
  - **NDD (No-Drift Development)**: Ein Feature-Branch wird sofort in `develop` gemergt, und was noch fehlt, wird auf einem neuen Branch behoben. Nur ein Branch, der andere Arbeit beschädigen würde, bleibt offen und übernimmt fortlaufend `develop`.

## Lizenz

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Jede Drittanbieterkomponente behält ihre eigene Lizenz.

Auf einem Windows-Host werden die Dateien eines Gasts unter `\\dsx` über WinFsp angezeigt:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Marken

Linux ist die eingetragene Marke von Linus Torvalds in den USA und anderen Ländern. Microsoft und
Windows sind Marken der Microsoft-Unternehmensgruppe. Apple, macOS und iOS sind Marken der Apple
Inc., eingetragen in den USA und anderen Ländern. iOS ist eine Marke oder eingetragene Marke von
Cisco in den USA und anderen Ländern und wird unter Lizenz verwendet. Ubuntu ist eine
eingetragene Marke von Canonical Ltd. Android ist eine Marke von Google LLC. DSX steht mit
keinem von ihnen in Verbindung und wird von ihnen weder unterstützt noch gesponsert.

## Star-Verlauf

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Star-Verlauf von thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
