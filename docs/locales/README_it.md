<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logo di DSX">

# Desktop Subsystem for Everything

**Le app di altri sistemi operativi come vere finestre sul desktop: veri sistemi guest, nessuna VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · **Italiano** · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX è un progetto open source indipendente. Non è affiliato a Microsoft, Apple, Canonical o
> Linux Foundation, né approvato o sponsorizzato da loro. Si veda
> [Marchi](#marchi).

## Che cos'è

DSX esegue sul suo desktop le app di un altro sistema operativo, ciascuna in una propria
finestra dell'host, con sotto il vero kernel e le vere librerie di quel sistema. Si colloca tra
un hypervisor e un livello di compatibilità: non è una macchina virtuale e non reimplementa il
sistema guest come fa Wine.

**Stato.** DSX è alla sua prima versione preliminare,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL esegue app Linux. DSW e DSG non eseguono ancora nessuna app: i loro programmi di
installazione sono lì per essere guardati, e `dsw-kernel` e `dsg-kernel` avviano i rispettivi
kernel in un terminale.

**DSA 2.0 è arrivato.** Ha una nuova architettura senza macchina virtuale: le app girano come normali processi dell'host sul vero kernel Linux e usano la memoria, i file e i dispositivi dell'host. L'articolo sull'architettura sarà pubblicato su arXiv.

## Sistemi guest

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logo di DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Distribuzioni&nbsp;Linux,&nbsp;Ubuntu&nbsp;per&nbsp;impostazione&nbsp;predefinita</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logo di DSW"><br><b>DSW</b><br>Windmill<br><sub>esegue&nbsp;app&nbsp;create&nbsp;per&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logo di DSG"><br><b>DSG</b><br>Galápagos<br><sub>esegue&nbsp;app&nbsp;create&nbsp;per&nbsp;macOS&nbsp;e&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>host:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Le build attuali sono per Windows, macOS e Linux. Android e WASM (un browser web) sono host previsti, e per loro non esiste ancora nessuna build.

- **Windmill**: le pale di un mulino a vento hanno la forma di telai di finestra, e girano: app
  per Windows in esecuzione su un altro sistema.
- **Galápagos**: la parte kernel di macOS si chiama Darwin, da Charles Darwin, e le Galápagos
  sono le isole dove egli osservò l'evoluzione. Come isole separate, ogni app gira nel proprio
  compartimento.

Le app Android girano nel progetto gemello,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Quando il sistema guest e l'host sono lo stesso sistema, il prodotto è una sandbox, e le sue app
portano ` (Sandbox)` dopo il nome.

## Architettura

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Architettura di DSX: processi del sistema guest in compartimenti di isolamento, il vero kernel come un processo dell'host, dispositivi usati tramite le API proprie dell'host dietro l'HAL" width="860">
</p>

## Che cosa lo rende diverso

- **Il vero kernel gira come un unico processo dell'host.** Per Linux, è nuovo solo `arch/` del
  kernel; tutto ciò che sta sopra è il vero kernel. DSG esegue il vero XNU. Come DSW esegua
  Windows è ancora da decidere.
- **Ogni processo del sistema guest è un processo dell'host con un compartimento di
  isolamento.** La funzione di virtualizzazione della CPU intercetta ogni chiamata di sistema
  del codice non modificato delle app e la consegna al processo del kernel. Il compartimento non
  contiene un kernel, quindi non c'è nessuna VM da avviare.
- **La memoria è quella dell'host.** Nessuna memoria fissa per una VM, nessuna prenotazione
  all'avvio e nessuna seconda cache dei file: la memoria delle app è normale memoria dei
  processi dell'host, l'host la comprime e la riduce, e Gestione attività mostra ogni processo
  del sistema guest.
- **I dispositivi funzionano come per qualsiasi programma dell'host.** Il processo del kernel
  chiama le API proprie dell'host dietro l'HAL, quindi non c'è nulla da inoltrare e nessun
  hardware virtuale. Un dispositivo si apre sull'host quando un'app del guest lo apre e viene
  rilasciato quando l'app lo chiude, e le app dell'host lo condividono come lo condividono tra
  loro. La grafica va al Vulkan dell'host, i file si leggono senza 9p o SMB, e la rete usa i
  socket dell'host.
- **Le finestre del sistema guest mantengono il proprio aspetto e acquisiscono le funzioni delle
  finestre dell'host**, come i layout di ancoraggio, il menu della finestra e le anteprime sulla
  barra delle applicazioni. Il desktop del guest può anche comparire come secondo schermo.

## Versioni supportate

### DSL

DSL include un proprio kernel ed esegue su di esso lo spazio utente di una distribuzione. La
distribuzione predefinita, Ubuntu, è supportata dalla 24.04 LTS in poi, e si possono aggiungere
Debian e Fedora. Una versione esce dall'elenco quando chi la pubblica ne termina il supporto
standard. Una distribuzione fornita come file `.wsl` si installa con
`dsl install --from-file <file>`.

Gli ambienti desktop (DE) si aggiungono a una distribuzione installata: GNOME, KDE Plasma, Zorin OS
Core e Wild OS (beta). `dsl desktop <distribution>` li elenca. Girano tutti sul kernel di quella
distribuzione, quindi aggiungerne uno non avvia un secondo kernel. Zorin OS Core e Wild OS sono per PC
x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL supporta Ubuntu 24.04 LTS e 26.04 LTS, Debian 13 e Fedora Linux 45" width="860">
</p>

### DSW

DSW sceglie la build di Windows che esegue e non ne modifica alcun file.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW supporta la versione 26H2" width="860">
</p>

DSW non include Windows. Lo si scarica da Microsoft tramite DSW, e la licenza e l'attivazione di Windows sono sue.

### DSG

DSG applica patch a XNU su una specifica versione rilasciata ed esegue lo spazio utente macOS corrispondente.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG supporta macOS 27" width="860">
</p>

## Contribuire

DSX è giovane ed è ancora in fase di stabilizzazione, quindi ogni segnalazione aiuta, che abbia o meno una correzione pronta.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Apri una issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Unisciti al Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Ha trovato un bug o ha un'idea?** [Apra una issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Descriva che cosa ha fatto e che cosa è successo, indicando il sottosistema (DSL, DSW o DSG),
  il suo sistema host e la sua versione, e la versione del guest.
- **Menzioni chi se ne occupa.** In una segnalazione di bug, menzioni la persona responsabile della parte:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Preferisce chiedere prima o semplicemente parlarne?** Venga sul
  [Discord](https://discord.gg/MtpQnR4eQQ). Domande, ciò che sta cercando di eseguire e
  i primi riscontri sono tutti benvenuti.
- **Vuole inviare una modifica?** Il lavoro si svolge sul branch `develop`; le versioni si
  preparano su `preview`, e `main` mostra il codice pubblicato. Apra le correzioni di bug verso `preview` e le nuove funzionalità verso `develop`, con una sola modifica
  logica per commit e un test per ogni cambiamento di comportamento. Il codice del protocollo
  generato non si modifica mai a mano. La preghiamo di non usare trattini lunghi (em dash) nel
  testo: un controllo del repository li rifiuta.
- **Come lavoriamo.** Usiamo tre pratiche insieme:
  - **SDD (Spec Driven Development)**: il requisito viene scritto e concordato prima del codice.
  - **TDD (Test Driven Development)**: prima si scrive un test che fallisce, poi la modifica lo fa passare.
  - **NDD (No-Drift Development)**: un branch di funzionalità viene unito subito a `develop`, e ciò che manca si corregge in un nuovo branch. Resta aperto solo un branch che romperebbe altro lavoro, e continua a integrare `develop`.

## Licenza

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Ogni componente di terze parti mantiene la propria licenza.

Su un host Windows, i file di un guest in `\\dsx` sono mostrati tramite WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Marchi

Linux è il marchio registrato di Linus Torvalds negli Stati Uniti e in altri paesi. Microsoft e
Windows sono marchi del gruppo di società Microsoft. Apple, macOS e iOS sono marchi di Apple
Inc., registrati negli Stati Uniti e in altri paesi. iOS è un marchio o un marchio registrato di
Cisco negli Stati Uniti e in altri paesi ed è usato su licenza. Ubuntu è un marchio registrato
di Canonical Ltd. Android è un marchio di Google LLC. DSX non è affiliato a nessuno di loro, né
approvato o sponsorizzato da loro.

## Cronologia delle stelle

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Cronologia delle stelle di thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
