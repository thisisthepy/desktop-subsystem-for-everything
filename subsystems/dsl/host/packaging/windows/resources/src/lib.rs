//! The names, version information and icon every DSL program carries, as resources of Windows.
//!
//! Task Manager and the taskbar name a program by them, and macOS by the property list in it. A program's build script calls [`embed`]
//! with its name of [`names`], and the installer's build fails for a program without one.

use std::path::Path;

use dsx_exe_resources::{languages::COUNT, Product, Program};

/// What every DSL program says of where it is from.
const PRODUCT: Product<'static> = Product {
    name: "Desktop Subsystem for Linux",
    company: "ThisIsThePy",
    version_variable: "DSL_VERSION",
};

/// DSL's logo.
const ICON: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../setup-ui/assets/logo.ico");

/// What the desktop calls a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Name {
    /// The same in every language.
    Same(&'static str),
    /// In every language, in the order of [`dsx_exe_resources::languages::TAGS`].
    In(&'static [&'static str; COUNT]),
}

pub mod names {
    //! What the desktop calls each DSL program. Renaming one is a change here alone.

    use super::Name;

    /// `dsl-hostd.exe`: each user's service.
    pub const SERVICE: Name = Name::Same("Desktop Subsystem for Linux Service");
    /// `dsl.exe`: the command.
    pub const COMMAND: Name = Name::Same("Desktop Subsystem for Linux command line");
    /// `dsl-open.exe`: what an entry of the start menu runs.
    pub const OPENER: Name = Name::In(&[
        "App opener for Linux",
        "Linux용 앱 실행기",
        "アプリ起動ツール (Linux 用)",
        "适用于 Linux 的应用启动器",
        "適用於 Linux 的應用程式啟動器",
        "Iniciador de aplicaciones para Linux",
        "Lanceur d'applications pour Linux",
        "App-Starter für Linux",
        "Iniciador de apps para Linux",
        "Средство запуска приложений для Linux",
        "Avvio app per Linux",
        "Trình mở ứng dụng cho Linux",
        "Pembuka aplikasi untuk Linux",
        "Uygulama başlatıcı (Linux için)",
    ]);
    /// `dsl-wm.exe`: which places the windows of the distributions' apps on the desktop.
    pub const WINDOW_MANAGER: Name = Name::In(&[
        "Window manager for Linux",
        "Linux용 창 관리자",
        "ウィンドウ マネージャー (Linux 用)",
        "适用于 Linux 的窗口管理器",
        "適用於 Linux 的視窗管理員",
        "Administrador de ventanas para Linux",
        "Gestionnaire de fenêtres pour Linux",
        "Fenstermanager für Linux",
        "Gerenciador de janelas para Linux",
        "Диспетчер окон для Linux",
        "Gestore finestre per Linux",
        "Trình quản lý cửa sổ cho Linux",
        "Pengelola jendela untuk Linux",
        "Pencere yöneticisi (Linux için)",
    ]);
    /// `dsl-app-window.exe`: which has the windows of one app of a distribution.
    pub const APP_WINDOW: Name = Name::In(&[
        "App window for Linux",
        "Linux용 앱 창",
        "アプリ ウィンドウ (Linux 用)",
        "适用于 Linux 的应用窗口",
        "適用於 Linux 的應用程式視窗",
        "Ventana de aplicación para Linux",
        "Fenêtre d'application pour Linux",
        "App-Fenster für Linux",
        "Janela de app para Linux",
        "Окно приложения для Linux",
        "Finestra app per Linux",
        "Cửa sổ ứng dụng cho Linux",
        "Jendela aplikasi untuk Linux",
        "Uygulama penceresi (Linux için)",
    ]);
    /// `dsl-cuda.exe`: what calls the graphics card's driver for the distributions' programs.
    pub const GPU: Name = Name::In(&[
        "GPU computing host for Linux",
        "Linux용 GPU 연산 호스트",
        "GPU 計算ホスト (Linux 用)",
        "适用于 Linux 的 GPU 计算主机",
        "適用於 Linux 的 GPU 運算主機",
        "Host de computación GPU para Linux",
        "Hôte de calcul GPU pour Linux",
        "GPU-Berechnungshost für Linux",
        "Host de computação GPU para Linux",
        "Узел вычислений на GPU для Linux",
        "Host di calcolo GPU per Linux",
        "Máy chủ tính toán GPU cho Linux",
        "Host komputasi GPU untuk Linux",
        "GPU hesaplama ana bilgisayarı (Linux için)",
    ]);
    /// `dsl-gfx.exe`: which draws what the distributions' apps draw with the GPU.
    pub const GRAPHICS: Name = Name::In(&[
        "Graphics renderer for Linux",
        "Linux용 그래픽 렌더러",
        "グラフィックス レンダラー (Linux 用)",
        "适用于 Linux 的图形渲染器",
        "適用於 Linux 的圖形轉譯器",
        "Procesador gráfico para Linux",
        "Moteur de rendu graphique pour Linux",
        "Grafikrenderer für Linux",
        "Renderizador gráfico para Linux",
        "Средство отрисовки графики для Linux",
        "Renderer grafico per Linux",
        "Trình kết xuất đồ họa cho Linux",
        "Perender grafis untuk Linux",
        "Grafik işleyici (Linux için)",
    ]);
    /// `dsl-kernel.exe`: which runs the distributions' kernel as a program of this computer.
    pub const KERNEL: Name = Name::In(&[
        "Kernel for Linux",
        "Linux용 커널",
        "カーネル (Linux 用)",
        "适用于 Linux 的内核",
        "適用於 Linux 的核心",
        "Kernel para Linux",
        "Noyau pour Linux",
        "Kernel für Linux",
        "Kernel para Linux",
        "Ядро для Linux",
        "Kernel per Linux",
        "Nhân cho Linux",
        "Kernel untuk Linux",
        "Çekirdek (Linux için)",
    ]);
    /// `dsl-process.exe`: the host process of each process of the distributions.
    pub const PROCESS: Name = Name::In(&[
        "Process host for Linux",
        "Linux용 프로세스 호스트",
        "プロセス ホスト (Linux 用)",
        "适用于 Linux 的进程主机",
        "適用於 Linux 的處理程序主機",
        "Host de procesos para Linux",
        "Hôte de processus pour Linux",
        "Prozesshost für Linux",
        "Host de processos para Linux",
        "Узел процессов для Linux",
        "Host dei processi per Linux",
        "Máy chủ tiến trình cho Linux",
        "Host proses untuk Linux",
        "İşlem ana bilgisayarı (Linux için)",
    ]);
    /// `dsl-notice.exe`: which tells a process of a distribution that it is about to be ended.
    pub const NOTICE: Name = Name::In(&[
        "App closing notice for Linux",
        "Linux용 앱 종료 알림",
        "アプリ終了通知 (Linux 用)",
        "适用于 Linux 的应用关闭通知",
        "適用於 Linux 的應用程式關閉通知",
        "Aviso de cierre de aplicaciones para Linux",
        "Avis de fermeture d'applications pour Linux",
        "App-Schließmeldung für Linux",
        "Aviso de encerramento de apps para Linux",
        "Уведомление о закрытии приложений для Linux",
        "Avviso di chiusura app per Linux",
        "Thông báo đóng ứng dụng cho Linux",
        "Pemberitahuan penutupan aplikasi untuk Linux",
        "Uygulama kapanış bildirimi (Linux için)",
    ]);
}

/// For a build script: gives the program `bin` its name, DSL's version and DSL's logo.
pub fn embed(bin: &str, name: &Name) {
    let (description, descriptions) = match name {
        Name::Same(name) => (*name, None),
        Name::In(names) => (names[0], Some(*names)),
    };
    let program = Program {
        bin,
        description,
        descriptions,
        icon: Path::new(ICON),
    };
    PRODUCT.embed(&program, Vec::new());
    // Not `dsl-open`: a copy of it is the program of each app's bundle, which has a list of its
    // own, and a program signed with another one inside does not start there.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") && bin != "dsl-open" {
        let out_dir = std::env::var("OUT_DIR").expect("a build script has OUT_DIR");
        let path = Path::new(&out_dir).join(format!("{bin}.plist"));
        std::fs::write(
            &path,
            property_list(bin, description, &PRODUCT.build_version()),
        )
        .unwrap_or_else(|why| panic!("writing {}: {why}", path.display()));
        println!(
            "cargo:rustc-link-arg-bin={bin}=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            path.display()
        );
    }
}

/// What macOS shows of a program that is in no bundle: the list of a bundle, inside it.
fn property_list(bin: &str, name: &str, version: &str) -> String {
    // The numbers of the version alone: macOS takes nothing else.
    let number = version.split('-').next().unwrap_or(version);
    let identifier = format!("org.thisisthepy.{}", bin.replace('-', "."));
    let entries: String = [
        ("CFBundleDevelopmentRegion", "en"),
        ("CFBundleExecutable", bin),
        ("CFBundleIdentifier", &identifier),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("CFBundleName", name),
        ("CFBundleDisplayName", name),
        ("CFBundleShortVersionString", number),
        ("CFBundleVersion", number),
        (
            "NSHumanReadableCopyright",
            "Apache License 2.0. Linux is a registered trademark of Linus Torvalds.",
        ),
    ]
    .iter()
    .map(|(key, value)| format!("<key>{key}</key><string>{value}</string>\n"))
    .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
{entries}</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr13_no_name_has_another_companys_mark() {
        let every = [
            names::SERVICE,
            names::COMMAND,
            names::OPENER,
            names::WINDOW_MANAGER,
            names::APP_WINDOW,
            names::GPU,
            names::GRAPHICS,
            names::KERNEL,
            names::PROCESS,
            names::NOTICE,
        ];
        for name in every {
            let texts = match name {
                Name::Same(text) => vec![text],
                Name::In(texts) => texts.to_vec(),
            };
            for text in texts {
                assert!(text.contains("Linux"), "{text} does not say what it is for");
                for mark in ["Windows", "Darwin", "Apple", "Ubuntu", "NVIDIA", "CUDA"] {
                    assert!(!text.contains(mark), "{text} has the mark {mark}");
                }
            }
        }
    }

    #[test]
    fn x_fr13_macos_names_a_program_by_the_list_in_it() {
        let list = property_list("dsl-kernel", "Kernel for Linux", "0.1.0-dev.7");
        assert!(list.contains("<key>CFBundleName</key><string>Kernel for Linux</string>"));
        assert!(list.contains("<string>org.thisisthepy.dsl.kernel</string>"));
        assert!(list.contains("<key>CFBundleVersion</key><string>0.1.0</string>"));
    }

    #[test]
    fn x_fr13_the_logo_is_an_icon_with_the_sizes_windows_shows() {
        let images = dsx_exe_resources::parse_ico(&std::fs::read(ICON).unwrap()).unwrap();
        for side in [16, 32, 48, 0] {
            assert!(images.iter().any(|image| image.width == side), "no {side}");
        }
    }
}
