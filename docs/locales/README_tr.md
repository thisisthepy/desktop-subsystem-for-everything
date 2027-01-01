<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="DSX logosu">

# Desktop Subsystem for Everything

**Başka işletim sistemlerinin uygulamaları gerçek masaüstü pencereleri olarak: gerçek konuk işletim sistemleri, VM yok.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · **Türkçe**

</div>

> DSX bağımsız bir açık kaynak projesidir. Microsoft, Apple, Canonical veya Linux Foundation ile
> bağlantılı değildir, onlar tarafından onaylanmamış ve desteklenmemektedir. Bkz.
> [Ticari markalar](#ticari-markalar).

## Nedir

DSX, başka bir işletim sisteminin uygulamalarını masaüstünüzde, her birini kendi ana bilgisayar
penceresinde, altta o sistemin gerçek çekirdeği ve gerçek kitaplıklarıyla çalıştırır. Bir
hipervizör ile bir uyumluluk katmanı arasında yer alır: sanal makine değildir ve Wine'ın yaptığı
gibi konuk sistemi yeniden yazmaz.

**Durum.** DSX ilk ön sürümünde:
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL Linux uygulamalarını çalıştırır. DSW ve DSG henüz hiçbir uygulama çalıştırmaz: yükleyicileri
göz atmanız için oradadır, `dsw-kernel` ve `dsg-kernel` ise çekirdeklerini bir terminalde
başlatır.

**DSA 2.0 çıktı.** Sanal makine kullanmayan yeni bir mimarisi var: uygulamalar gerçek Linux çekirdeği üzerinde sıradan ana bilgisayar işlemleri olarak çalışır ve ana bilgisayarın belleğini, dosyalarını ve aygıtlarını kullanır. Mimariyi anlatan makale arXiv'de yayımlanacak.

## Konuk sistemler

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="DSL logosu"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Linux&nbsp;dağıtımları,&nbsp;varsayılan&nbsp;olarak&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="DSW logosu"><br><b>DSW</b><br>Windmill<br><sub>Microsoft&nbsp;Windows&nbsp;için&nbsp;geliştirilen&nbsp;uygulamaları&nbsp;çalıştırır</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="DSG logosu"><br><b>DSG</b><br>Galápagos<br><sub>macOS&nbsp;ve&nbsp;iOS&nbsp;için&nbsp;geliştirilen&nbsp;uygulamaları&nbsp;çalıştırır</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>ana bilgisayarlar:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>ana bilgisayarlar:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>ana bilgisayarlar:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Bugünkü derlemeler Windows, macOS ve Linux içindir. Android ve WASM (bir web tarayıcısı) planlanan ana bilgisayarlardır ve bunlar için henüz bir derleme yoktur.

- **Windmill**: bir yel değirmeninin kanatları pencere çerçevesi biçimindedir ve döner: Windows
  uygulamaları başka bir sistemde çalışır.
- **Galápagos**: macOS'un çekirdek tarafının adı, Charles Darwin'den gelen Darwin'dir;
  Galápagos ise Darwin'in evrimi gözlemlediği adalardır. Birbirinden ayrı adalar gibi her
  uygulama kendi bölmesinde çalışır.

Android uygulamaları kardeş proje
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android)
içinde çalışır. Konuk sistem ile ana bilgisayar aynı sistem olduğunda ürün bir korumalı alandır
(sandbox) ve uygulamalarının adından sonra ` (Sandbox)` gelir.

## Mimari

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="DSX mimarisi: yalıtım bölmelerindeki konuk süreçler, tek bir ana bilgisayar süreci olarak gerçek çekirdek, HAL arkasında ana bilgisayarın kendi API'leriyle kullanılan cihazlar" width="860">
</p>

## Onu farklı kılan ne

- **Gerçek çekirdek tek bir ana bilgisayar süreci olarak çalışır.** Linux için yalnızca
  çekirdeğin `arch/` kısmı yenidir; üstündeki her şey gerçek çekirdektir. DSG gerçek XNU'yu
  çalıştırır. DSW'nin Windows'u nasıl çalıştıracağına henüz karar verilmedi.
- **Her konuk süreç, yalıtım bölmesi olan bir ana bilgisayar sürecidir.** İşlemcinin
  sanallaştırma özelliği, değiştirilmemiş uygulama kodunun her sistem çağrısını yakalar ve
  çekirdek sürecine iletir. Bölmede çekirdek yoktur, dolayısıyla başlatılacak bir VM de yoktur.
- **Bellek ana bilgisayarındır.** Sabit VM belleği, açılışta ayrılan alan ve ikinci bir dosya
  önbelleği yoktur: uygulama belleği sıradan ana bilgisayar süreci belleğidir, ana bilgisayar
  onu sıkıştırır ve kırpar, görev yöneticisi de her konuk süreci gösterir.
- **Cihazlar, herhangi bir ana bilgisayar programında olduğu gibi çalışır.** Çekirdek süreci HAL
  arkasında ana bilgisayarın kendi API'lerini çağırır, dolayısıyla aktarılacak bir şey ve sanal
  donanım yoktur. Bir cihaz, konuk uygulama onu açtığında ana bilgisayarda açılır, uygulama
  kapattığında serbest bırakılır; ana bilgisayar uygulamaları da onu birbirleriyle paylaştıkları
  gibi paylaşır. Grafikler ana bilgisayarın Vulkan'ına gider, dosyalar 9p veya SMB olmadan
  okunur ve ağ, ana bilgisayarın soketlerini kullanır.
- **Konuk pencereler kendi görünümlerini korur ve ana bilgisayarın pencere özelliklerini
  kazanır**; örneğin ek düzenleri, pencere menüsü ve görev çubuğu önizlemeleri. Konuk masaüstü
  ikinci bir ekran olarak da görünebilir.

## Sürüm desteği

### DSL

DSL kendi çekirdeğiyle gelir ve bir dağıtımın kullanıcı alanını onun üzerinde çalıştırır.
Varsayılan dağıtım Ubuntu, 24.04 LTS'ten itibaren desteklenir; Debian ve Fedora eklenebilir.
Yayımcısı standart desteği sona erdiren bir sürüm listeden çıkar. `.wsl` dosyası olarak gelen
bir dağıtım `dsl install --from-file <file>` ile yüklenir.

Masaüstü ortamları (DE) yüklü bir dağıtıma eklenir: GNOME, KDE Plasma, Zorin OS Core ve Wild OS
(beta). `dsl desktop <distribution>` bunları listeler. Hepsi o dağıtımın çekirdeği üzerinde çalışır,
bu yüzden birini eklemek ikinci bir çekirdek başlatmaz. Zorin OS Core ve Wild OS x86_64 bilgisayarlar
içindir.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL, Ubuntu 24.04 LTS ve 26.04 LTS, Debian 13 ve Fedora Linux 45'i destekler" width="860">
</p>

### DSW

DSW, çalıştırdığı Windows derlemesini kendisi seçer ve dosyalarının hiçbirini değiştirmez.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW 26H2 sürümünü destekler" width="860">
</p>

DSW, Windows ile birlikte gelmez. Windows'u DSW aracılığıyla Microsoft'tan indirirsiniz; Windows lisansı ve etkinleştirmesi size aittir.

### DSG

DSG, XNU'yu sabitlenmiş tek bir sürümde yamalar ve ona karşılık gelen macOS kullanıcı alanını çalıştırır.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG, macOS 27'yi destekler" width="860">
</p>

## Katkıda bulunma

DSX henüz genç ve kararlı hâle getirilmekte; bu yüzden elinizde bir düzeltme olsun olmasın her bildirim yardımcı olur.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Sorun açın" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Discord'a katılın" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Bir hata mı buldunuz veya bir fikriniz mi var?** [Bir sorun açın](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Ne yaptığınızı ve ne olduğunu, alt sistemi (DSL, DSW veya DSG), ana bilgisayar sisteminizi ve
  sürümünü ve konuk sürümünü belirterek yazın.
- **Sorumlu kişiyi etiketleyin.** Hata bildirirken ilgili bölümden sorumlu kişiden bahsedin:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Önce sormak veya sadece konuşmak mı istiyorsunuz?**
  [Discord](https://discord.gg/MtpQnR4eQQ)'a gelin. Sorular, çalıştırmaya çalıştığınız şeyler
  ve erken geri bildirimler orada memnuniyetle karşılanır.
- **Bir değişiklik mi gönderiyorsunuz?** Çalışma `develop` dalında yapılır; sürümler `preview` dalında
  hazırlanır ve `main` yayımlanan kodu gösterir.
  Hata düzeltmelerini `preview`'a, yeni özellikleri `develop`'a karşı, commit başına tek bir mantıksal değişiklik ve her davranış
  değişikliği için bir test ile açın. Üretilen protokol kodu hiçbir zaman elle düzenlenmez. Lütfen
  metinlerde uzun tire (em dash) kullanmayın: bir depo denetimi bunları reddeder.
- **Nasıl çalışıyoruz.** Üç yöntemi birlikte kullanıyoruz:
  - **SDD (Spec Driven Development)**: gereksinim koddan önce yazılır ve üzerinde anlaşılır.
  - **TDD (Test Driven Development)**: önce başarısız olan bir test yazılır, değişiklik de onu geçirir.
  - **NDD (No-Drift Development)**: özellik dalı hemen `develop` dalına birleştirilir, eksik kalanlar yeni bir dalda düzeltilir. Yalnızca başka işleri bozacak bir dal açık kalır ve `develop` dalını sürekli kendine birleştirir.

## Lisans

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Her üçüncü taraf bileşeni kendi lisansını korur.

Windows ana bilgisayarında, `\\dsx` altındaki konuk dosyaları WinFsp aracılığıyla gösterilir:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Ticari markalar

Linux, Linus Torvalds'ın ABD'de ve diğer ülkelerdeki tescilli ticari markasıdır. Microsoft ve
Windows, Microsoft şirketler grubunun ticari markalarıdır. Apple, macOS ve iOS, Apple Inc.'in
ABD'de ve diğer ülkelerde tescilli ticari markalarıdır. iOS, Cisco'nun ABD'de ve diğer ülkelerde
ticari markası veya tescilli ticari markasıdır ve lisansla kullanılmaktadır. Ubuntu, Canonical
Ltd.'nin tescilli ticari markasıdır. Android, Google LLC'nin ticari markasıdır. DSX bunların
hiçbiriyle bağlantılı değildir, onlar tarafından onaylanmamış ve desteklenmemektedir.

## Yıldız geçmişi

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-everything yıldız geçmişi" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
