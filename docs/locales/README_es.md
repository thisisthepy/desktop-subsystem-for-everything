<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logotipo de DSX">

# Desktop Subsystem for Everything

**Aplicaciones de otros sistemas operativos como ventanas de escritorio de verdad: sistemas invitados reales, sin VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · **Español** · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX es un proyecto independiente de código abierto. No está afiliado a Microsoft, Apple,
> Canonical ni la Linux Foundation, ni cuenta con su respaldo o patrocinio. Consulte
> [Marcas comerciales](#marcas-comerciales).

## Qué es

DSX ejecuta en su escritorio las aplicaciones de otro sistema operativo, cada una en su propia
ventana del host, con el kernel real y las bibliotecas reales de ese sistema por debajo. Se
sitúa entre un hipervisor y una capa de compatibilidad: no es una máquina virtual, y no
reimplementa el sistema invitado como hace Wine.

**Estado.** DSX está en su primera versión preliminar,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL ejecuta aplicaciones de Linux. DSW y DSG todavía no ejecutan ninguna aplicación: sus
instaladores están ahí para echarles un vistazo, y `dsw-kernel` y `dsg-kernel` arrancan sus
kernels en un terminal.

**Ya está aquí DSA 2.0.** Tiene una arquitectura nueva sin máquina virtual: las aplicaciones se ejecutan como procesos normales del host sobre el kernel real de Linux y usan la memoria, los archivos y los dispositivos del host. El artículo sobre la arquitectura se publicará en arXiv.

## Sistemas invitados

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logotipo de DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Distribuciones&nbsp;Linux,&nbsp;Ubuntu&nbsp;de&nbsp;forma&nbsp;predeterminada</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logotipo de DSW"><br><b>DSW</b><br>Windmill<br><sub>ejecuta&nbsp;aplicaciones&nbsp;creadas&nbsp;para&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logotipo de DSG"><br><b>DSG</b><br>Galápagos<br><sub>ejecuta&nbsp;aplicaciones&nbsp;creadas&nbsp;para&nbsp;macOS&nbsp;e&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Las compilaciones actuales son para Windows, macOS y Linux. Android y WASM (un navegador web) son hosts previstos, y todavía no existe ninguna compilación para ellos.

- **Windmill**: las aspas de un molino de viento tienen forma de marcos de ventana, y giran:
  aplicaciones de Windows ejecutándose en otro sistema.
- **Galápagos**: la parte del kernel de macOS se llama Darwin, por Charles Darwin, y las
  Galápagos son las islas donde observó la evolución. Como islas separadas, cada aplicación se
  ejecuta en su propio compartimento.

Las aplicaciones de Android se ejecutan en el proyecto hermano,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Cuando el sistema invitado y el host son el mismo, el producto es un entorno aislado (sandbox),
y sus aplicaciones llevan ` (Sandbox)` después del nombre.

## Arquitectura

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Arquitectura de DSX: procesos del sistema invitado en compartimentos de aislamiento, el kernel real como un proceso del host, dispositivos usados mediante las API propias del host detrás de la HAL" width="860">
</p>

## Qué lo hace diferente

- **El kernel real se ejecuta como un solo proceso del host.** En el caso de Linux, solo
  `arch/` del kernel es nuevo; todo lo que está por encima es el kernel real. DSG ejecuta el
  XNU real. Todavía se está decidiendo cómo ejecuta DSW Windows.
- **Cada proceso del sistema invitado es un proceso del host con un compartimento de
  aislamiento.** La función de virtualización de la CPU captura cada llamada al sistema del
  código sin modificar de las aplicaciones y la entrega al proceso del kernel. El compartimento
  no contiene ningún kernel, así que no hay ninguna VM que arrancar.
- **La memoria es la del host.** No hay memoria fija de VM, ni reserva al arrancar, ni una
  segunda caché de archivos: la memoria de las aplicaciones es memoria normal de procesos del
  host, el host la comprime y la recorta, y el administrador de tareas muestra cada proceso del
  sistema invitado.
- **Los dispositivos funcionan como para cualquier programa del host.** El proceso del kernel
  llama a las API propias del host detrás de la HAL, así que no hay nada que traspasar ni
  hardware virtual. Un dispositivo se abre en el host cuando una aplicación invitada lo abre y
  se libera cuando la aplicación lo cierra, y las aplicaciones del host lo comparten como lo
  comparten entre sí. Los gráficos van al Vulkan del host, los archivos se leen sin 9p ni SMB,
  y la red usa los sockets del host.
- **Las ventanas del sistema invitado conservan su propio aspecto y ganan las funciones de
  ventana del host**, como los diseños de acoplamiento, el menú de ventana y las vistas previas
  de la barra de tareas. El escritorio invitado también puede aparecer como una segunda
  pantalla.

## Versiones compatibles

### DSL

DSL incluye su propio kernel y ejecuta sobre él el espacio de usuario de una distribución. La
distribución predeterminada, Ubuntu, es compatible a partir de la 24.04 LTS, y se pueden añadir
Debian y Fedora. Una versión sale de la lista cuando quien la publica pone fin a su soporte
estándar. Una distribución que se entrega como archivo `.wsl` se instala con
`dsl install --from-file <file>`.

Los entornos de escritorio (DE) se añaden a una distribución instalada: GNOME, KDE Plasma, Zorin OS
Core y Wild OS (beta). `dsl desktop <distribution>` los enumera. Todos se ejecutan sobre el kernel de
esa distribución, así que añadir uno no arranca un segundo kernel. Zorin OS Core y Wild OS son para
equipos x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL es compatible con Ubuntu 24.04 LTS y 26.04 LTS, Debian 13 y Fedora Linux 45" width="860">
</p>

### DSW

DSW elige la compilación de Windows que ejecuta y no cambia ninguno de sus archivos.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW es compatible con la versión 26H2" width="860">
</p>

DSW no incluye Windows. Usted lo descarga de Microsoft a través de DSW, y la licencia y la activación de Windows son suyas.

### DSG

DSG aplica parches a XNU en una versión publicada concreta y ejecuta el espacio de usuario de macOS correspondiente.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG es compatible con macOS 27" width="860">
</p>

## Cómo contribuir

DSX es joven y todavía se está estabilizando, así que cada informe ayuda, tenga o no una corrección a mano.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Abrir una incidencia" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Unirse al Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **¿Ha encontrado un error o tiene una idea?** [Abra una incidencia](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Indique lo que hizo y lo que ocurrió, con el subsistema (DSL, DSW o DSG), su sistema host y
  su versión, y la versión del sistema invitado.
- **Mencione a la persona responsable.** Al informar de un error, mencione a quien se ocupa de esa parte:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **¿Prefiere preguntar antes o simplemente comentarlo?** Venga al
  [Discord](https://discord.gg/MtpQnR4eQQ). Allí son bienvenidas las preguntas, lo que
  intenta ejecutar y las primeras impresiones.
- **¿Va a enviar un cambio?** El trabajo se hace en la rama `develop`; las versiones se
  preparan en `preview`, y `main` muestra el código publicado. Abra las correcciones de errores contra `preview` y las funciones nuevas contra `develop`, con un cambio lógico por commit y
  una prueba para cada cambio de comportamiento. El código de protocolo generado nunca se
  edita a mano. Por favor, no use rayas (em dash) en el texto: una comprobación del
  repositorio las rechaza.
- **Cómo trabajamos.** Usamos tres prácticas a la vez:
  - **SDD (Spec Driven Development)**: el requisito se escribe y se acuerda antes que el código.
  - **TDD (Test Driven Development)**: primero se escribe una prueba que falla y el cambio hace que pase.
  - **NDD (No-Drift Development)**: una rama de funcionalidad se fusiona en `develop` de inmediato, y lo que falte se corrige en una rama nueva. Solo queda abierta la rama que rompería otro trabajo, y sigue incorporando `develop`.

## Licencia

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Cada componente de terceros conserva su propia licencia.

En un host Windows, los archivos de un sistema invitado en `\\dsx` se muestran mediante WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Marcas comerciales

Linux es la marca registrada de Linus Torvalds en EE. UU. y en otros países. Microsoft y Windows
son marcas comerciales del grupo de empresas Microsoft. Apple, macOS e iOS son marcas
comerciales de Apple Inc., registradas en EE. UU. y en otros países. iOS es una marca comercial
o marca registrada de Cisco en EE. UU. y en otros países y se usa bajo licencia. Ubuntu es una
marca registrada de Canonical Ltd. Android es una marca comercial de Google LLC. DSX no está
afiliado a ninguna de ellas, ni cuenta con su respaldo o patrocinio.

## Historial de estrellas

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Historial de estrellas de thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
