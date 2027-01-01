<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logo de DSX">

# Desktop Subsystem for Everything

**Des applications d'autres systèmes d'exploitation en vraies fenêtres de bureau : de vrais systèmes invités, sans VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · **Français** · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX est un projet open source indépendant. Il n'est ni affilié à Microsoft, Apple, Canonical
> ou à la Linux Foundation, ni approuvé ou parrainé par eux. Voir
> [Marques](#marques).

## Présentation

DSX exécute sur votre bureau les applications d'un autre système d'exploitation, chacune dans sa
propre fenêtre de l'hôte, avec le vrai noyau et les vraies bibliothèques de ce système en
dessous. Il se situe entre un hyperviseur et une couche de compatibilité : ce n'est pas une
machine virtuelle, et il ne réimplémente pas le système invité comme le fait Wine.

**État.** DSX en est à sa première préversion,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL exécute des applications Linux. DSW et DSG n'exécutent encore aucune application : leurs
programmes d'installation sont là pour que vous puissiez les regarder, et `dsw-kernel` et
`dsg-kernel` démarrent leurs noyaux dans un terminal.

**DSA 2.0 est là.** Il repose sur une nouvelle architecture sans machine virtuelle : les applications s'exécutent comme des processus ordinaires de l'hôte sur le vrai noyau Linux et utilisent la mémoire, les fichiers et les périphériques de l'hôte. L'article présentant l'architecture sera publié sur arXiv.

## Systèmes invités

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logo de DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Distributions&nbsp;Linux,&nbsp;Ubuntu&nbsp;par&nbsp;défaut</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logo de DSW"><br><b>DSW</b><br>Windmill<br><sub>exécute&nbsp;les&nbsp;applications&nbsp;conçues&nbsp;pour&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logo de DSG"><br><b>DSG</b><br>Galápagos<br><sub>exécute&nbsp;les&nbsp;applications&nbsp;conçues&nbsp;pour&nbsp;macOS&nbsp;et&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>hôtes :&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hôtes :&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hôtes :&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Les builds actuels sont destinés à Windows, macOS et Linux. Android et WASM (un navigateur web) sont des hôtes prévus, et aucun build n'existe encore pour eux.

- **Windmill** : les ailes d'un moulin à vent ont la forme de cadres de fenêtre, et elles
  tournent : des applications Windows qui fonctionnent sur un autre système.
- **Galápagos** : la partie noyau de macOS s'appelle Darwin, d'après Charles Darwin, et les
  Galápagos sont les îles où il a observé l'évolution. Comme des îles séparées, chaque
  application s'exécute dans son propre compartiment.

Les applications Android s'exécutent dans le projet frère,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Lorsque le système invité et l'hôte sont le même système, le produit est un bac à sable, et ses
applications portent ` (Sandbox)` après leur nom.

## Architecture

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Architecture de DSX : processus du système invité dans des compartiments d'isolation, le vrai noyau comme un processus de l'hôte, périphériques utilisés par les API propres de l'hôte derrière la HAL" width="860">
</p>

## Ce qui le distingue

- **Le vrai noyau s'exécute comme un seul processus de l'hôte.** Pour Linux, seul le `arch/` du
  noyau est nouveau ; tout ce qui est au-dessus est le vrai noyau. DSG exécute le vrai XNU. La
  manière dont DSW exécute Windows est encore en cours de décision.
- **Chaque processus du système invité est un processus de l'hôte avec un compartiment
  d'isolation.** La fonction de virtualisation du processeur intercepte chaque appel système du
  code d'application non modifié et le transmet au processus du noyau. Le compartiment ne
  contient aucun noyau, il n'y a donc aucune VM à démarrer.
- **La mémoire est celle de l'hôte.** Pas de mémoire de VM fixe, pas de réservation au démarrage
  ni de second cache de fichiers : la mémoire des applications est la mémoire ordinaire des
  processus de l'hôte, l'hôte la compresse et la réduit, et le gestionnaire des tâches affiche
  chaque processus du système invité.
- **Les périphériques fonctionnent comme pour n'importe quel programme de l'hôte.** Le processus
  du noyau appelle les API propres de l'hôte derrière la HAL, il n'y a donc rien à transférer au
  système invité et aucun matériel virtuel. Un périphérique s'ouvre sur l'hôte quand une
  application invitée l'ouvre et se libère quand l'application le ferme, et les applications de
  l'hôte le partagent comme elles le partagent entre elles. Les graphismes passent par le Vulkan
  de l'hôte, les fichiers sont lus sans 9p ni SMB, et le réseau utilise les sockets de l'hôte.
- **Les fenêtres du système invité gardent leur propre apparence et gagnent les fonctions de
  fenêtre de l'hôte**, comme les dispositions d'ancrage, le menu de la fenêtre et les aperçus de
  la barre des tâches. Le bureau invité peut aussi apparaître comme un second écran.

## Versions prises en charge

### DSL

DSL fournit son propre noyau et exécute dessus l'espace utilisateur d'une distribution. La
distribution par défaut, Ubuntu, est prise en charge à partir de la 24.04 LTS, et Debian et
Fedora peuvent être ajoutées. Une version quitte la liste lorsque son éditeur met fin à son
support standard. Une distribution livrée sous forme de fichier `.wsl` s'installe avec
`dsl install --from-file <file>`.

Les environnements de bureau (DE) s'ajoutent à une distribution installée : GNOME, KDE Plasma, Zorin
OS Core et Wild OS (bêta). `dsl desktop <distribution>` les énumère. Ils s'exécutent tous sur le noyau
de cette distribution : en ajouter un ne démarre donc pas de second noyau. Zorin OS Core et Wild OS
sont destinés aux PC x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL prend en charge Ubuntu 24.04 LTS et 26.04 LTS, Debian 13 et Fedora Linux 45" width="860">
</p>

### DSW

DSW choisit le build de Windows qu'il exécute et ne modifie aucun de ses fichiers.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW prend en charge la version 26H2" width="860">
</p>

DSW ne fournit pas Windows. Vous le téléchargez auprès de Microsoft par l'intermédiaire de DSW, et la licence et l'activation de Windows sont les vôtres.

### DSG

DSG applique des correctifs à XNU sur une version publiée précise et exécute l'espace utilisateur macOS correspondant.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG prend en charge macOS 27" width="860">
</p>

## Contribuer

DSX est jeune et encore en cours de stabilisation : chaque signalement aide, que vous ayez ou non un correctif sous la main.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Ouvrir un ticket" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Rejoindre le Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Vous avez trouvé un bogue ou vous avez une idée ?** [Ouvrez un ticket](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Dites ce que vous avez fait et ce qui s'est passé, avec le sous-système (DSL, DSW ou DSG),
  votre système hôte et sa version, et la version du système invité.
- **Mentionnez la personne responsable.** Dans un rapport de bogue, mentionnez la personne chargée de la partie
  concernée : [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Vous voulez d'abord poser une question ou simplement en discuter ?** Rejoignez le
  [Discord](https://discord.gg/MtpQnR4eQQ). Les questions, ce que vous essayez de faire
  fonctionner et les premiers retours y sont tous les bienvenus.
- **Vous envoyez une modification ?** Le travail se fait sur la branche `develop` ; les versions
  se préparent sur `preview`, et `main` montre le code publié. Ouvrez les corrections de bogues vers `preview` et les nouvelles fonctionnalités vers `develop`, avec une modification
  logique par commit et un test pour chaque changement de comportement. Le code de protocole
  généré n'est jamais modifié à la main. Merci de ne pas utiliser de tirets cadratins dans le
  texte : une vérification du dépôt les refuse.
- **Notre façon de travailler.** Nous utilisons trois pratiques ensemble :
  - **SDD (Spec Driven Development)**: l'exigence est écrite et validée avant le code.
  - **TDD (Test Driven Development)**: un test qui échoue vient d'abord, puis la modification le fait réussir.
  - **NDD (No-Drift Development)**: une branche de fonctionnalité est fusionnée tout de suite dans `develop`, et ce qui manque encore est corrigé sur une nouvelle branche. Seule une branche qui casserait d'autres travaux reste ouverte, et elle continue d'intégrer `develop`.

## Licence

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Chaque composant tiers conserve sa propre licence.

Sur un hôte Windows, les fichiers d'un système invité sous `\\dsx` sont affichés par WinFsp :
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Marques

Linux est la marque déposée de Linus Torvalds aux États-Unis et dans d'autres pays. Microsoft et
Windows sont des marques du groupe de sociétés Microsoft. Apple, macOS et iOS sont des marques
d'Apple Inc., déposées aux États-Unis et dans d'autres pays. iOS est une marque ou une marque
déposée de Cisco aux États-Unis et dans d'autres pays, utilisée sous licence. Ubuntu est une
marque déposée de Canonical Ltd. Android est une marque de Google LLC. DSX n'est affilié à aucun
d'entre eux, ni approuvé ou parrainé par eux.

## Historique des étoiles

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Historique des étoiles de thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
