//! The words of the notices, in the languages of the user interface.

use dsx_base::ui_language::UiLanguage;

use super::{About, Text};

/// The title, the text and the two buttons for a program that waits, and those for an app that is not there.
/// `{0}` is the name, and `{1}` how much is to come.
fn words(language: UiLanguage) -> [&'static str; 8] {
    match language {
        UiLanguage::English => [
            "{0} is waiting for the internet",
            "A part that {0} needs is not on this computer yet. It goes on by itself once this computer can reach the internet.",
            "Try again",
            "Close app",
            "{0} is not on this computer yet",
            "{1} will be downloaded once this computer is connected to the internet, and then it opens.",
            "Open when connected",
            "Cancel",
        ],
        UiLanguage::Korean => [
            "{0}: 인터넷 연결을 기다리고 있습니다",
            "{0}에 필요한 부분을 아직 이 컴퓨터에 받지 않았습니다. 인터넷에 연결되면 저절로 이어 갑니다.",
            "다시 시도",
            "앱 닫기",
            "{0}: 아직 이 컴퓨터에 받지 않았습니다",
            "인터넷에 연결되면 {1}를 받아서 엽니다.",
            "연결되면 열기",
            "취소",
        ],
        UiLanguage::Japanese => [
            "{0} はインターネット接続を待っています",
            "{0} に必要な部分がまだこのコンピューターにありません。インターネットに接続すると自動的に続行します。",
            "再試行",
            "アプリを閉じる",
            "{0} はまだこのコンピューターにありません",
            "インターネットに接続すると {1} をダウンロードして開きます。",
            "接続したら開く",
            "キャンセル",
        ],
        UiLanguage::ChineseSimplified => [
            "{0} 正在等待互联网连接",
            "{0} 所需的一部分尚未下载到这台电脑。连接到互联网后会自动继续。",
            "重试",
            "关闭应用",
            "{0} 尚未下载到这台电脑",
            "连接到互联网后将下载 {1}，然后打开。",
            "连接后打开",
            "取消",
        ],
        UiLanguage::ChineseTraditional => [
            "{0} 正在等待網際網路連線",
            "{0} 需要的一部分尚未下載到這部電腦。連線到網際網路後會自動繼續。",
            "重試",
            "關閉應用程式",
            "{0} 尚未下載到這部電腦",
            "連線到網際網路後會下載 {1}，然後開啟。",
            "連線後開啟",
            "取消",
        ],
        UiLanguage::Spanish => [
            "{0} está esperando a Internet",
            "Una parte que {0} necesita aún no está en este equipo. Continuará por sí solo cuando haya conexión a Internet.",
            "Reintentar",
            "Cerrar aplicación",
            "{0} aún no está en este equipo",
            "Cuando haya conexión a Internet se descargarán {1} y se abrirá.",
            "Abrir al conectarse",
            "Cancelar",
        ],
        UiLanguage::French => [
            "{0} attend Internet",
            "Une partie dont {0} a besoin n'est pas encore sur cet ordinateur. L'application continuera d'elle-même dès qu'Internet sera accessible.",
            "Réessayer",
            "Fermer l'application",
            "{0} n'est pas encore sur cet ordinateur",
            "{1} seront téléchargés dès qu'Internet sera accessible, puis l'application s'ouvrira.",
            "Ouvrir une fois connecté",
            "Annuler",
        ],
        UiLanguage::German => [
            "{0} wartet auf das Internet",
            "Ein Teil, den {0} braucht, ist noch nicht auf diesem Computer. Es geht von selbst weiter, sobald das Internet erreichbar ist.",
            "Wiederholen",
            "App schließen",
            "{0} ist noch nicht auf diesem Computer",
            "Sobald das Internet erreichbar ist, werden {1} heruntergeladen und die App wird geöffnet.",
            "Bei Verbindung öffnen",
            "Abbrechen",
        ],
        UiLanguage::PortugueseBrazil => [
            "{0} está aguardando a internet",
            "Uma parte de que {0} precisa ainda não está neste computador. Ele continua sozinho quando houver conexão com a internet.",
            "Tentar novamente",
            "Fechar aplicativo",
            "{0} ainda não está neste computador",
            "Quando houver conexão com a internet, {1} serão baixados e o aplicativo será aberto.",
            "Abrir ao conectar",
            "Cancelar",
        ],
        UiLanguage::Russian => [
            "{0} ожидает подключения к интернету",
            "Нужной для {0} части ещё нет на этом компьютере. Работа продолжится сама, когда появится подключение к интернету.",
            "Повторить",
            "Закрыть приложение",
            "{0} ещё нет на этом компьютере",
            "Когда появится подключение к интернету, будет загружено {1}, и приложение откроется.",
            "Открыть при подключении",
            "Отмена",
        ],
        UiLanguage::Italian => [
            "{0} è in attesa di Internet",
            "Una parte necessaria a {0} non è ancora su questo computer. Continuerà da sola quando Internet sarà raggiungibile.",
            "Riprova",
            "Chiudi app",
            "{0} non è ancora su questo computer",
            "Quando Internet sarà raggiungibile verranno scaricati {1} e l'app si aprirà.",
            "Apri quando connesso",
            "Annulla",
        ],
        UiLanguage::Vietnamese => [
            "{0} đang chờ kết nối Internet",
            "Một phần mà {0} cần chưa có trên máy tính này. Ứng dụng sẽ tự tiếp tục khi có kết nối Internet.",
            "Thử lại",
            "Đóng ứng dụng",
            "{0} chưa có trên máy tính này",
            "Khi có kết nối Internet, {1} sẽ được tải xuống rồi ứng dụng sẽ mở.",
            "Mở khi có kết nối",
            "Hủy",
        ],
        UiLanguage::Indonesian => [
            "{0} menunggu internet",
            "Bagian yang diperlukan {0} belum ada di komputer ini. Aplikasi akan lanjut sendiri setelah terhubung ke internet.",
            "Coba lagi",
            "Tutup aplikasi",
            "{0} belum ada di komputer ini",
            "Setelah terhubung ke internet, {1} akan diunduh lalu aplikasi dibuka.",
            "Buka saat terhubung",
            "Batal",
        ],
        UiLanguage::Turkish => [
            "{0} internet bağlantısını bekliyor",
            "{0} için gereken bir bölüm henüz bu bilgisayarda yok. İnternete bağlanınca kendiliğinden devam eder.",
            "Yeniden dene",
            "Uygulamayı kapat",
            "{0} henüz bu bilgisayarda yok",
            "İnternete bağlanınca {1} indirilecek ve uygulama açılacak.",
            "Bağlanınca aç",
            "İptal",
        ],
    }
}

fn size(bytes: u64) -> String {
    // Rounded up: something is to come.
    match bytes.div_ceil(1 << 20) {
        mb @ 0..1024 => format!("{mb} MB"),
        mb => format!("{:.1} GB", mb as f64 / 1024.0),
    }
}

pub(super) fn text(about: &About, language: UiLanguage) -> Text {
    let words = words(language);
    let (words, name, bytes) = match about {
        About::Waits { name, .. } => (&words[..4], name, 0),
        About::Absent { name, bytes } => (&words[4..], name, *bytes),
    };
    let size = size(bytes);
    // The name is put in last, as it may have anything in it.
    let word = |at: usize| words[at].replace("{1}", &size).replace("{0}", name);
    Text {
        title: word(0),
        body: word(1),
        first: word(2),
        second: word(3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr37_every_language_says_what_waits_and_how_much_is_to_come() {
        for language in UiLanguage::ALL {
            let name = "a {1} b".to_owned();
            let waits = About::Waits {
                name: name.clone(),
                guest: "ubuntu-24.04".into(),
                number: 1,
                at_terminal: false,
            };
            let waits = text(&waits, language);
            assert!(waits.title.contains(&name) && waits.body.contains(&name));
            let bytes = (11 << 20) + 1;
            let absent = text(
                &About::Absent {
                    name: name.clone(),
                    bytes,
                },
                language,
            );
            assert!(absent.title.contains(&name) && absent.body.contains("12 MB"));
            for one in [waits, absent] {
                assert!(!one.first.is_empty() && one.first != one.second);
            }
        }
        assert_eq!(size(3 << 29), "1.5 GB");
    }
}
