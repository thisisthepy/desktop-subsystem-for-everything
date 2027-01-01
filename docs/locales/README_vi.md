<div align="center">

<img src="../../.github/assets/dsx-logo.svg" width="112" height="112" alt="Logo DSX">

# Desktop Subsystem for Everything

**Ứng dụng của hệ điều hành khác thành cửa sổ thật trên màn hình nền: hệ điều hành khách thật, không dùng VM.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE)

[English](../../README.md) · [한국어](README_ko.md) · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · **Tiếng Việt** · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSX là một dự án mã nguồn mở độc lập. DSX không liên kết với Microsoft, Apple, Canonical hay
> Linux Foundation, và không được các tổ chức này xác nhận hoặc tài trợ. Xem
> [Nhãn hiệu](#nhãn-hiệu).

## DSX là gì

DSX chạy ứng dụng của một hệ điều hành khác trên màn hình nền của bạn, mỗi ứng dụng trong một
cửa sổ máy chủ riêng, bên dưới là nhân thật và thư viện thật của hệ điều hành đó. DSX nằm giữa
trình giám sát máy ảo (hypervisor) và lớp tương thích: nó không phải máy ảo, và không triển khai
lại hệ điều hành khách như Wine.

**Trạng thái.** DSX đang ở bản phát hành thử đầu tiên,
[v0.0.1](https://github.com/thisisthepy/desktop-subsystem-for-everything/releases/tag/v0.0.1).
DSL chạy được ứng dụng Linux. DSW và DSG chưa chạy được ứng dụng nào: trình cài đặt của chúng có
sẵn để xem thử, còn `dsw-kernel` và `dsg-kernel` khởi động nhân của chúng trong terminal.

**DSA 2.0 đã ra mắt.** Phiên bản này có kiến trúc mới không dùng máy ảo: ứng dụng chạy như các tiến trình thông thường của máy chủ trên nhân Linux thật và dùng bộ nhớ, tệp và thiết bị của máy chủ. Bài báo về kiến trúc này sẽ được công bố trên arXiv.

## Hệ điều hành khách

<table>
  <tr>
    <td align="center"><img src="../../.github/assets/dsl-logo.svg" width="80" height="80" alt="Logo DSL"><br><b>DSL</b><br>Desktop Subsystem for Linux<br><sub>Các&nbsp;bản&nbsp;phân&nbsp;phối&nbsp;Linux,&nbsp;mặc&nbsp;định&nbsp;là&nbsp;Ubuntu</sub></td>
    <td align="center"><img src="../../.github/assets/dsw-logo.svg" width="80" height="80" alt="Logo DSW"><br><b>DSW</b><br>Windmill<br><sub>chạy&nbsp;ứng&nbsp;dụng&nbsp;được&nbsp;xây&nbsp;dựng&nbsp;cho&nbsp;Microsoft&nbsp;Windows</sub></td>
    <td align="center"><img src="../../.github/assets/dsg-logo.svg" width="80" height="80" alt="Logo DSG"><br><b>DSG</b><br>Galápagos<br><sub>chạy&nbsp;ứng&nbsp;dụng&nbsp;được&nbsp;xây&nbsp;dựng&nbsp;cho&nbsp;macOS&nbsp;và&nbsp;iOS</sub></td>
  </tr>
  <tr>
    <td align="center"><sub>máy chủ:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>máy chủ:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
    <td align="center"><sub>máy chủ:&nbsp;Windows,&nbsp;macOS,&nbsp;Linux,&nbsp;Android,&nbsp;WASM</sub></td>
  </tr>
</table>

Các bản dựng hiện nay dành cho Windows, macOS và Linux. Android và WASM (trình duyệt web) là các máy chủ nằm trong kế hoạch, và chưa có bản dựng nào cho chúng.

- **Windmill**: cánh cối xay gió có hình dạng giống khung cửa sổ, và chúng quay: ứng dụng
  Windows chạy trên một hệ điều hành khác.
- **Galápagos**: phần nhân của macOS có tên là Darwin, theo tên Charles Darwin, còn Galápagos là
  quần đảo nơi ông quan sát sự tiến hóa. Giống như những hòn đảo tách biệt, mỗi ứng dụng chạy
  trong ngăn cách ly riêng.

Ứng dụng Android chạy trong dự án anh em,
[Desktop Subsystem for Android (DSA)](https://github.com/thisisthepy/desktop-subsystem-for-android).
Khi hệ điều hành khách và máy chủ là cùng một hệ, sản phẩm là một sandbox, và tên các ứng dụng
của nó có thêm ` (Sandbox)` ở sau.

## Kiến trúc

<p align="center">
  <img src="../../.github/assets/dsx-architecture.svg" alt="Kiến trúc DSX: các tiến trình khách trong ngăn cách ly, nhân thật chạy như một tiến trình của máy chủ, thiết bị được dùng qua API riêng của máy chủ sau HAL" width="860">
</p>

## Điều gì khác biệt

- **Nhân thật chạy như một tiến trình duy nhất của máy chủ.** Với Linux, chỉ `arch/` của nhân là
  mới; mọi thứ phía trên đều là nhân thật. DSG chạy XNU thật. Việc DSW chạy Windows bằng cách
  nào vẫn đang được quyết định.
- **Mỗi tiến trình khách là một tiến trình của máy chủ có ngăn cách ly.** Tính năng ảo hóa của
  CPU bắt mọi lệnh gọi hệ thống từ mã ứng dụng không sửa đổi và chuyển cho tiến trình nhân. Ngăn
  cách ly không chứa nhân, nên không có VM nào phải khởi động.
- **Bộ nhớ là của máy chủ.** Không có bộ nhớ VM cố định, không dành trước khi khởi động và không
  có bộ đệm tệp thứ hai: bộ nhớ ứng dụng là bộ nhớ tiến trình thông thường của máy chủ, máy chủ
  nén và thu gọn nó, và trình quản lý tác vụ hiển thị từng tiến trình khách.
- **Thiết bị hoạt động như với bất kỳ chương trình nào của máy chủ.** Tiến trình nhân gọi API
  riêng của máy chủ sau HAL, nên không có gì phải chuyển tiếp và không có phần cứng ảo. Thiết bị
  được mở trên máy chủ khi một ứng dụng khách mở nó và được giải phóng khi ứng dụng đóng nó, và
  ứng dụng của máy chủ dùng chung thiết bị như cách chúng dùng chung với nhau. Đồ họa đi tới
  Vulkan của máy chủ, tệp được đọc mà không cần 9p hay SMB, và mạng dùng socket của máy chủ.
- **Cửa sổ khách giữ nguyên giao diện của mình và có thêm các tính năng cửa sổ của máy chủ**,
  như bố cục snap, menu cửa sổ và bản xem trước trên thanh tác vụ. Màn hình nền của hệ điều hành
  khách cũng có thể hiện ra như một màn hình thứ hai.

## Phiên bản được hỗ trợ

### DSL

DSL đi kèm nhân riêng và chạy không gian người dùng của một bản phân phối trên đó. Bản phân phối
mặc định, Ubuntu, được hỗ trợ từ 24.04 LTS trở lên, và có thể thêm Debian và Fedora. Một phiên
bản rời khỏi danh sách khi nhà phát hành kết thúc hỗ trợ tiêu chuẩn cho nó. Bản phân phối ở dạng
tệp `.wsl` được cài bằng `dsl install --from-file <file>`.

Môi trường desktop (DE) được thêm vào một bản phân phối đã cài: GNOME, KDE Plasma, Zorin OS Core và
Wild OS (beta). `dsl desktop <distribution>` liệt kê chúng. Tất cả đều chạy trên nhân của bản phân
phối đó, nên thêm một môi trường không khởi động nhân thứ hai. Zorin OS Core và Wild OS dành cho PC
x86_64.

<p align="center">
  <img src="../../.github/assets/dsl-support.svg" alt="DSL hỗ trợ Ubuntu 24.04 LTS và 26.04 LTS, Debian 13 và Fedora Linux 45" width="860">
</p>

### DSW

DSW chọn bản dựng Windows mà nó chạy, và không thay đổi tệp nào của bản dựng đó.

<p align="center">
  <img src="../../.github/assets/dsw-support.svg" alt="DSW hỗ trợ phiên bản 26H2" width="860">
</p>

DSW không kèm theo Windows. Bạn tải Windows từ Microsoft thông qua DSW, và giấy phép cùng việc kích hoạt Windows là của bạn.

### DSG

DSG vá XNU tại một bản phát hành cố định và chạy không gian người dùng macOS tương ứng.

<p align="center">
  <img src="../../.github/assets/dsg-support.svg" alt="DSG hỗ trợ macOS 27" width="860">
</p>

## Đóng góp

DSX còn non trẻ và vẫn đang được ổn định, nên mọi báo cáo đều hữu ích, dù bạn đã có cách sửa hay chưa.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new"><img alt="Mở một issue" src="https://img.shields.io/badge/GitHub-open%20an%20issue-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Tham gia Discord" src="https://img.shields.io/badge/Discord-join%20the%20chat-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **Phát hiện lỗi hoặc có ý tưởng?** [Mở một issue](https://github.com/thisisthepy/desktop-subsystem-for-everything/issues/new).
  Hãy cho biết bạn đã làm gì và chuyện gì xảy ra, kèm hệ thống con (DSL, DSW hoặc DSG), hệ điều
  hành máy chủ và phiên bản của nó, cùng phiên bản hệ điều hành khách.
- **Gắn thẻ người phụ trách.** Khi báo lỗi, hãy nhắc đến người phụ trách phần liên quan:
  [@b-re-w](https://github.com/b-re-w) (DSX Core, DSA), [@sung0911](https://github.com/sung0911) (DSA), [@nrono](https://github.com/nrono) (DSW), [@jookite](https://github.com/jookite) (DSG).
- **Muốn hỏi trước hoặc chỉ muốn trao đổi?** Hãy đến
  [Discord](https://discord.gg/MtpQnR4eQQ). Ở đó luôn hoan nghênh câu hỏi, những gì bạn
  đang thử chạy và phản hồi sớm.
- **Gửi một thay đổi?** Công việc diễn ra trên nhánh `develop`, các bản phát hành được
  chuẩn bị trên `preview`, và `main` hiển thị mã đã xuất bản. Hãy
  mở pull request sửa lỗi vào `preview` và tính năng mới vào `develop`, với một thay đổi logic cho mỗi commit và một bài kiểm thử cho mỗi
  thay đổi hành vi. Mã giao thức được sinh ra không bao giờ được sửa bằng tay. Xin đừng dùng dấu
  gạch ngang dài (em dash) trong văn bản: một kiểm tra của kho mã sẽ từ chối chúng.
- **Cách chúng tôi làm việc.** Chúng tôi dùng kết hợp ba phương pháp:
  - **SDD (Spec Driven Development)**: yêu cầu được viết ra và thống nhất trước khi viết mã.
  - **TDD (Test Driven Development)**: viết trước một bài kiểm thử thất bại, rồi thay đổi mã để nó vượt qua.
  - **NDD (No-Drift Development)**: nhánh tính năng được hợp nhất ngay vào `develop`, phần còn thiếu được sửa trên một nhánh mới. Chỉ nhánh có thể làm hỏng công việc khác mới được để mở, và nhánh đó liên tục hợp nhất `develop` vào chính nó.

## Giấy phép

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-everything/blob/main/LICENSE).
Mỗi thành phần bên thứ ba giữ giấy phép riêng của nó.

Trên máy chủ Windows, tệp của hệ điều hành khách tại `\\dsx` được hiển thị qua WinFsp:
[WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

## Nhãn hiệu

Linux là nhãn hiệu đã đăng ký của Linus Torvalds tại Hoa Kỳ và các quốc gia khác. Microsoft và
Windows là nhãn hiệu của nhóm công ty Microsoft. Apple, macOS và iOS là nhãn hiệu của Apple Inc.,
được đăng ký tại Hoa Kỳ và các quốc gia khác. iOS là nhãn hiệu hoặc nhãn hiệu đã đăng ký của
Cisco tại Hoa Kỳ và các quốc gia khác và được sử dụng theo giấy phép. Ubuntu là nhãn hiệu đã
đăng ký của Canonical Ltd. Android là nhãn hiệu của Google LLC. DSX không liên kết với bất kỳ
bên nào trong số này, và không được họ xác nhận hoặc tài trợ.

## Lịch sử sao

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-everything&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" />
    <img alt="Lịch sử sao của thisisthepy/desktop-subsystem-for-everything" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-everything&type=Date" width="720" />
  </picture>
</a>
