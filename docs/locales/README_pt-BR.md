<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logotipo do DSX">

# Desktop Subsystem for Everything

**Apps de outros sistemas operacionais como janelas de verdade na área de trabalho: sistemas convidados reais, sem VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · **Português (Brasil)** · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> O DSX é um projeto de código aberto independente. Ele não é afiliado à Microsoft, à Apple, à
> Canonical nem à Linux Foundation, nem endossado ou patrocinado por elas. Consulte
> [Marcas registradas](#marcas-registradas).

## O que é

O DSX roda na sua área de trabalho os apps de outro sistema operacional, cada um em sua própria
janela do host, com o kernel real e as bibliotecas reais desse sistema por baixo. Ele fica entre
um hipervisor e uma camada de compatibilidade: não é uma máquina virtual e não reimplementa o
sistema convidado como o Wine faz.

**Status.** O DSX está em sua primeira versão de pré-lançamento,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
O DSL roda apps Linux. O DSW e o DSG ainda não rodam nenhum app: os instaladores deles estão lá
para você dar uma olhada, e `dsw-kernel` e `dsg-kernel` iniciam os kernels em um terminal.

**O DSA 2.0 chegou.** Ele tem uma nova arquitetura sem máquina virtual: os apps rodam como processos comuns do host sobre o kernel Linux real e usam a memória, os arquivos e os dispositivos do host. O artigo sobre a arquitetura será publicado no arXiv.

## Sistemas convidados

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logotipo do DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Distribuições&nbsp;Linux,&nbsp;Ubuntu&nbsp;por&nbsp;padrão</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logotipo do DSW"><br><b>DSW</b><br>Windmill<br><sub>roda&nbsp;apps&nbsp;feitos&nbsp;para&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logotipo do DSG"><br><b>DSG</b><br>Galápagos<br><sub>roda&nbsp;apps&nbsp;feitos&nbsp;para&nbsp;macOS&nbsp;e&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>hosts:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

As builds atuais são para Windows, macOS e Linux. Android e WASM (um navegador web) são hosts planejados, e ainda não existe nenhuma build para eles.

- **Windmill**: as pás de um moinho de vento têm a forma de molduras de janela, e elas giram:
  apps do Windows rodando em outro sistema.
- **Galápagos**: a parte do kernel do macOS se chama Darwin, em homenagem a Charles Darwin, e as
  Galápagos são as ilhas onde ele observou a evolução. Como ilhas separadas, cada app roda em
  seu próprio compartimento.

Os apps Android rodam no projeto irmão,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Quando o sistema convidado e o host são o mesmo sistema, o produto é um sandbox, e os apps dele
levam ` (Sandbox)` depois do nome.

## Arquitetura

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Arquitetura do DSX: processos do sistema convidado em compartimentos de isolamento, o kernel real como um processo do host, dispositivos usados pelas APIs do próprio host por trás da HAL" width="860">
</p>

## O que o torna diferente

- **O kernel real roda como um único processo do host.** No caso do Linux, apenas o `arch/` do
  kernel é novo; tudo acima dele é o kernel real. O DSG roda o XNU real. Como o DSW roda o
  Windows ainda está sendo decidido.
- **Cada processo do sistema convidado é um processo do host com um compartimento de
  isolamento.** O recurso de virtualização da CPU captura cada chamada de sistema do código de
  app sem modificações e a entrega ao processo do kernel. O compartimento não contém kernel,
  então não há VM para inicializar.
- **A memória é a do host.** Não há memória fixa de VM, reserva na inicialização nem um segundo
  cache de arquivos: a memória dos apps é memória comum de processos do host, o host a comprime
  e a reduz, e o gerenciador de tarefas mostra cada processo do sistema convidado.
- **Os dispositivos funcionam como para qualquer programa do host.** O processo do kernel chama
  as APIs do próprio host por trás da HAL, então não há nada para repassar nem hardware virtual.
  Um dispositivo é aberto no host quando um app convidado o abre e é liberado quando o app o
  fecha, e os apps do host o compartilham como o compartilham entre si. Os gráficos vão para o
  Vulkan do host, os arquivos são lidos sem 9p nem SMB, e a rede usa os sockets do host.
- **As janelas do sistema convidado mantêm a própria aparência e ganham os recursos de janela do
  host**, como os layouts de ajuste, o menu da janela e as miniaturas na barra de tarefas. A
  área de trabalho do convidado também pode aparecer como uma segunda tela.

## Versões compatíveis

### DSL

O DSL traz o próprio kernel e roda sobre ele o espaço de usuário de uma distribuição. A
distribuição padrão, o Ubuntu, é compatível a partir do 24.04 LTS, e é possível adicionar o
Debian e o Fedora. Uma versão sai da lista quando quem a publica encerra o suporte padrão. Uma
distribuição que vem como arquivo `.wsl` é instalada com `dsl install --from-file <file>`.

Os ambientes de desktop (DEs) são adicionados a uma distribuição instalada: GNOME, KDE Plasma, Zorin
OS Core e Wild OS (beta). `dsl desktop <distribution>` os lista. Todos rodam no kernel dessa
distribuição, então adicionar um não inicia um segundo kernel. Zorin OS Core e Wild OS são para PCs
x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="O DSL é compatível com Ubuntu 24.04 LTS e 26.04 LTS, Debian 13 e Fedora Linux 45" width="860">
</p>

### DSW

O DSW escolhe a build do Windows que ele roda e não altera nenhum dos arquivos dela.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="O DSW é compatível com a versão 26H2" width="860">
</p>

O DSW não inclui o Windows. Você o baixa da Microsoft por meio do DSW, e a licença e a ativação do Windows são suas.

### DSG

O DSG aplica patches ao XNU em uma versão fixa e roda o espaço de usuário do macOS correspondente.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="O DSG é compatível com o macOS 27" width="860">
</p>

## Como contribuir

O DSX é novo e ainda está sendo estabilizado, então todo relato ajuda, tenha você ou não uma correção em mãos.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Abrir uma issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Entrar no Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Encontrou um bug ou tem uma ideia?** [Abra uma issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Diga o que você fez e o que aconteceu, com o subsistema (DSL, DSW ou DSG), o seu sistema host
  e a versão dele, e a versão do sistema convidado.
- **Marque quem cuida da parte.** Ao relatar um bug, mencione a pessoa responsável pela parte:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Quer perguntar antes ou só conversar?** Venha para o
  [Discord](https://discord.gg/MtpQnR4eQQ). Perguntas, o que você está tentando rodar e
  primeiras impressões são todos bem-vindos lá.
- **Vai enviar uma alteração?** O trabalho acontece no branch `develop`; as versões são
  preparadas em `preview`, e `main` mostra o código publicado. Abra correções de bugs contra `preview` e novos recursos contra `develop`, com uma alteração lógica por commit e um
  teste para cada mudança de comportamento. O código de protocolo gerado nunca é editado à mão.
  Não use travessões longos (em dash) no texto: uma verificação do repositório os rejeita.
- **Como trabalhamos.** Usamos três práticas em conjunto:
  - **SDD (Spec Driven Development)**: o requisito é escrito e acordado antes do código.
  - **TDD (Test Driven Development)**: primeiro vem um teste que falha, e a mudança faz com que ele passe.
  - **NDD (No-Drift Development)**: uma branch de funcionalidade é mesclada em `develop` imediatamente, e o que ainda falta é corrigido em uma nova branch. Só fica aberta a branch que quebraria outro trabalho, e ela continua incorporando `develop`.

## Licença

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Cada componente de terceiros mantém a própria licença.

Em um host Windows, os arquivos de um sistema convidado em `\\dsx` são exibidos pelo WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Marcas registradas

Linux é a marca registrada de Linus Torvalds nos EUA e em outros países. Microsoft e Windows são
marcas registradas do grupo de empresas Microsoft. Apple, macOS e iOS são marcas da Apple Inc.,
registradas nos EUA e em outros países. iOS é uma marca ou marca registrada da Cisco nos EUA e
em outros países e é usada sob licença. Ubuntu é uma marca registrada da Canonical Ltd. Android
é uma marca registrada da Google LLC. O DSX não é afiliado a nenhuma delas, nem endossado ou
patrocinado por elas.

## Histórico de estrelas

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Histórico de estrelas de thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
