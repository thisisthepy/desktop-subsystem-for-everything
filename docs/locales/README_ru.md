<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Логотип DSX">

# Desktop Subsystem for Everything

**Приложения других операционных систем в виде настоящих окон рабочего стола: настоящие гостевые ОС, без виртуальной машины.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · **Русский** · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX это независимый проект с открытым исходным кодом. Он не связан с Microsoft, Apple,
> Canonical или Linux Foundation, не одобрен и не спонсируется ими. См. раздел
> [Товарные знаки](#товарные-знаки).

## Что это такое

DSX запускает приложения другой операционной системы на вашем рабочем столе, каждое в своём окне
хоста, а под ними работают настоящее ядро и настоящие библиотеки этой системы. Он занимает место
между гипервизором и слоем совместимости: это не виртуальная машина, и он не реализует гостевую
систему заново, как это делает Wine.

**Состояние.** DSX находится на стадии первой предварительной версии,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL запускает приложения Linux. DSW и DSG пока не запускают ни одного приложения: их установщики
выложены для ознакомления, а `dsw-kernel` и `dsg-kernel` запускают свои ядра в терминале.

**DSA 2.0 вышла.** В ней новая архитектура без виртуальной машины: приложения работают как обычные процессы хоста на настоящем ядре Linux и используют память, файлы и устройства хоста. Статья об архитектуре будет опубликована на arXiv.

## Гостевые системы

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Логотип DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Дистрибутивы&nbsp;Linux,&nbsp;по&nbsp;умолчанию&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Логотип DSW"><br><b>DSW</b><br>Windmill<br><sub>запускает&nbsp;приложения&nbsp;для&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Логотип DSG"><br><b>DSG</b><br>Galápagos<br><sub>запускает&nbsp;приложения&nbsp;для&nbsp;macOS&nbsp;и&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>хосты:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>хосты:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>хосты:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Нынешние сборки предназначены для Windows, macOS и Linux. Android и WASM (веб-браузер) запланированы как хосты, и сборок для них пока нет.

- **Windmill**: лопасти ветряной мельницы по форме напоминают оконные рамы, и они вращаются:
  приложения Windows работают в другой системе.
- **Galápagos**: ядерная часть macOS называется Darwin, в честь Чарлза Дарвина, а Галапагосы это
  острова, на которых он наблюдал эволюцию. Как обособленные острова, каждое приложение работает
  в своём отсеке.

Приложения Android работают в родственном проекте,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Когда гостевая система и хост совпадают, продукт становится песочницей, а к названиям её
приложений добавляется ` (Sandbox)`.

## Архитектура

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Архитектура DSX: гостевые процессы в отсеках изоляции, настоящее ядро как один процесс хоста, устройства через собственные API хоста за HAL" width="860">
</p>

## Чем это отличается

- **Настоящее ядро работает как один процесс хоста.** В случае Linux новым является только
  `arch/` ядра; всё, что выше, это настоящее ядро. DSG запускает настоящий XNU. Как DSW будет
  запускать Windows, ещё не решено.
- **Каждый гостевой процесс это процесс хоста с отсеком изоляции.** Функция виртуализации
  процессора перехватывает каждый системный вызов неизменённого кода приложения и передаёт его
  процессу ядра. В отсеке нет ядра, поэтому нет и виртуальной машины, которую нужно загружать.
- **Память принадлежит хосту.** Нет фиксированной памяти виртуальной машины, резервирования при
  загрузке и второго файлового кэша: память приложений это обычная память процессов хоста, хост
  сжимает и урезает её, а диспетчер задач показывает каждый гостевой процесс.
- **Устройства работают так же, как для любой программы хоста.** Процесс ядра за HAL вызывает
  собственные API хоста, поэтому ничего не нужно пробрасывать и нет виртуального оборудования.
  Устройство открывается на хосте, когда гостевое приложение открывает его, и освобождается,
  когда приложение его закрывает, а приложения хоста делят его с ним так же, как друг с другом.
  Графика идёт в Vulkan хоста, файлы читаются без 9p и SMB, а сеть использует сокеты хоста.
- **Гостевые окна сохраняют свой вид и получают оконные возможности хоста**, такие как макеты
  прикрепления, системное меню окна и миниатюры на панели задач. Гостевой рабочий стол может
  также отображаться как второй экран.

## Поддерживаемые версии

### DSL

DSL поставляется с собственным ядром и запускает на нём пользовательское пространство
дистрибутива. Дистрибутив по умолчанию, Ubuntu, поддерживается начиная с 24.04 LTS, можно
добавить Debian и Fedora. Версия исключается из списка, когда её издатель прекращает стандартную
поддержку. Дистрибутив, поставляемый в виде файла `.wsl`, устанавливается командой
`dsl install --from-file <file>`.

Окружения рабочего стола (DE) добавляются в установленный дистрибутив: GNOME, KDE Plasma, Zorin OS
Core и Wild OS (бета). `dsl desktop <distribution>` выводит их список. Все они работают на ядре этого
дистрибутива, поэтому добавление окружения не запускает второе ядро. Zorin OS Core и Wild OS
предназначены для ПК с x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL поддерживает Ubuntu 24.04 LTS и 26.04 LTS, Debian 13 и Fedora Linux 45" width="860">
</p>

### DSW

DSW выбирает сборку Windows, которую запускает, и не изменяет ни одного из её файлов.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW поддерживает версию 26H2" width="860">
</p>

DSW не поставляет Windows. Вы скачиваете её у Microsoft через DSW, а лицензия и активация Windows принадлежат вам.

### DSG

DSG накладывает патчи на XNU одного зафиксированного выпуска и запускает соответствующее пользовательское пространство macOS.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG поддерживает macOS 27" width="860">
</p>

## Участие в проекте

DSX ещё молод и проходит стабилизацию, поэтому помогает каждое сообщение, есть у вас готовое исправление или нет.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Открыть задачу" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Присоединиться к Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Нашли ошибку или есть идея?** [Откройте задачу](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Опишите, что вы делали и что произошло, укажите подсистему (DSL, DSW или DSG), свою систему
  хоста и её версию, а также версию гостевой системы.
- **Отметьте ответственного.** В сообщении об ошибке упомяните того, кто отвечает за эту часть:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Хотите сначала спросить или просто обсудить?** Приходите в
  [Discord](https://discord.gg/MtpQnR4eQQ). Там рады вопросам, рассказам о том, что вы
  пытаетесь запустить, и ранним отзывам.
- **Отправляете изменение?** Работа ведётся в ветке `develop`, выпуски готовятся в `preview`,
  а `main` показывает опубликованный код.
  Открывайте запросы на слияние с исправлениями ошибок в `preview`, а с новыми возможностями в `develop`, по одному логическому изменению на коммит и с тестом
  на каждое изменение поведения. Сгенерированный код протокола никогда не правится вручную.
  Пожалуйста, не используйте в тексте длинное тире: проверка репозитория его отклоняет.
- **Как мы работаем.** Мы сочетаем три подхода:
  - **SDD (Spec Driven Development)**: требование записывается и согласуется до написания кода.
  - **TDD (Test Driven Development)**: сначала пишется падающий тест, затем изменение, с которым он проходит.
  - **NDD (No-Drift Development)**: ветка с новой функцией сразу сливается в `develop`, а недостающее исправляется в новой ветке. Открытой остаётся только ветка, которая сломала бы другую работу, и она постоянно вливает в себя `develop`.

## Лицензия

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Каждый сторонний компонент сохраняет свою лицензию.

На хосте Windows файлы гостевой системы в `\\dsx` отображаются через WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Товарные знаки

Linux является зарегистрированным товарным знаком Linus Torvalds в США и других странах.
Microsoft и Windows являются товарными знаками группы компаний Microsoft. Apple, macOS и iOS
являются товарными знаками Apple Inc., зарегистрированными в США и других странах. iOS является
товарным знаком или зарегистрированным товарным знаком Cisco в США и других странах и
используется по лицензии. Ubuntu является зарегистрированным товарным знаком Canonical Ltd.
Android является товарным знаком Google LLC. DSX не связан ни с кем из них, не одобрен и не
спонсируется ими.

## История звёзд

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="История звёзд thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
