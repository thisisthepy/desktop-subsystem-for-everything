namespace Dsx.Setup
{
    /// <summary>The words of a subsystem that has programs and a command, and nothing to be chosen. Its
    /// <c>Own.cs</c> gives <c>Title</c>, the <c>Command</c> that starts it, and <c>Kept</c>, the folder with what
    /// it makes for a user, or null.</summary>
    internal static partial class Text
    {
        internal static readonly string[] Commands = { Command };

        /// <summary>This setup changes no setting of the computer, so it never asks.</summary>
        public static string VirtualizationIntro => string.Empty;

        public static string VirtualizationAsk => string.Empty;

        /// <summary>What setup does, on its first screen.</summary>
        public static string InstallText => Pick(
            "Setup installs {product} for every user of this computer. This is an early version to look at: its kernel starts, and no app runs in it yet.",
            "설치 프로그램이 이 컴퓨터의 모든 사용자가 쓸 {product}를 설치합니다. 살펴보기 위한 초기 버전입니다. 커널은 켜지지만 아직 앱은 실행되지 않습니다.",
            "このコンピューターのすべてのユーザー向けに {product} をインストールします。これは確認用の初期バージョンです。カーネルは起動しますが、アプリはまだ動きません。",
            "安装程序将为这台计算机的所有用户安装 {product}。这是供查看的早期版本：其内核可以启动，但还不能运行应用。",
            "安裝程式會為這台電腦的所有使用者安裝 {product}。這是供查看的早期版本：其核心可以啟動，但還無法執行應用程式。",
            "El programa instala {product} para todos los usuarios de este equipo. Es una versión temprana para examinar: su núcleo se inicia, pero todavía no ejecuta ninguna aplicación.",
            "Le programme installe {product} pour tous les utilisateurs de cet ordinateur. C'est une version préliminaire à découvrir : son noyau démarre, mais aucune application n'y fonctionne encore.",
            "Setup installiert {product} für alle Benutzer dieses Computers. Dies ist eine frühe Version zum Ansehen: Der Kernel startet, aber es läuft noch keine App darin.",
            "O programa instala {product} para todos os usuários deste computador. Esta é uma versão inicial para conhecer: o kernel inicia, mas nenhum aplicativo funciona nele ainda.",
            "Программа установит {product} для всех пользователей этого компьютера. Это ранняя версия для ознакомления: ядро запускается, но приложения в ней пока не работают.",
            "Il programma installa {product} per tutti gli utenti di questo computer. È una versione iniziale da esaminare: il kernel si avvia, ma nessuna app vi funziona ancora.",
            "Trình cài đặt sẽ cài {product} cho mọi người dùng của máy tính này. Đây là phiên bản sớm để xem thử: nhân khởi động được, nhưng chưa chạy được ứng dụng nào.",
            "Penyiapan memasang {product} untuk semua pengguna komputer ini. Ini versi awal untuk dilihat: kernelnya bisa dimulai, tetapi belum ada aplikasi yang berjalan.",
            "Kurulum, {product} programını bu bilgisayarın tüm kullanıcıları için yükler. Bu, incelenmek üzere erken bir sürümdür: çekirdeği başlar, ancak içinde henüz hiçbir uygulama çalışmaz.").Replace("{product}", Title);

        public static string LegalAfter => Pick(
            ". {product} is an independent open-source project, not affiliated with or endorsed by Microsoft or Apple.",
            "에 동의하는 것으로 봅니다. {product}는 독립적인 오픈 소스 프로젝트이며, Microsoft나 Apple과 제휴하거나 그 보증을 받지 않습니다.",
            " に同意したことになります。{product} は独立したオープンソース プロジェクトで、Microsoft および Apple とは提携しておらず、承認も受けていません。",
            "。{product} 是一个独立的开源项目，与 Microsoft 或 Apple 没有关联，也未获得二者的认可。",
            "。{product} 是獨立的開放原始碼專案，與 Microsoft 或 Apple 沒有任何關聯，也未獲得其背書。",
            ". {product} es un proyecto independiente de código abierto, no afiliado a Microsoft ni a Apple ni respaldado por ellos.",
            ". {product} est un projet open source indépendant, ni affilié à Microsoft ou à Apple, ni approuvé par eux.",
            " zu. {product} ist ein unabhängiges Open-Source-Projekt, das mit Microsoft oder Apple weder verbunden ist noch von ihnen unterstützt wird.",
            ". O {product} é um projeto de código aberto independente, não afiliado à Microsoft nem à Apple, nem endossado por elas.",
            ". {product} является независимым проектом с открытым исходным кодом, не связан с Microsoft или Apple и не одобрен ими.",
            ". {product} è un progetto open source indipendente, non affiliato a Microsoft o Apple né approvato da loro.",
            ". {product} là một dự án mã nguồn mở độc lập, không liên kết với Microsoft hay Apple và không được họ xác nhận.",
            ". {product} adalah proyek sumber terbuka yang independen, tidak berafiliasi dengan dan tidak didukung oleh Microsoft maupun Apple.",
            "'ı kabul etmiş olursunuz. {product} bağımsız bir açık kaynak projesidir; Microsoft veya Apple ile bağlantılı değildir ve onlar tarafından onaylanmamıştır.").Replace("{product}", Title);

        public static string ModifyText => Pick(
            "{product} is installed. Repair puts back missing or damaged files. Uninstall removes {product} for every user of this computer.",
            "{product}가 설치되어 있습니다. 복구하면 없어지거나 손상된 파일을 되돌립니다. 제거하면 이 컴퓨터의 모든 사용자에게서 {product}를 지웁니다.",
            "{product} はインストールされています。修復すると、なくなったファイルや壊れたファイルを元に戻します。アンインストールすると、このコンピューターのすべてのユーザーから {product} を削除します。",
            "{product} 已安装。修复会恢复缺失或损坏的文件。卸载会为这台计算机的所有用户删除 {product}。",
            "{product} 已安裝。修復會還原遺失或損毀的檔案。解除安裝會為這台電腦的所有使用者移除 {product}。",
            "{product} está instalado. Reparar repone los archivos que faltan o están dañados. Desinstalar quita {product} para todos los usuarios de este equipo.",
            "{product} est installé. Réparer remet les fichiers manquants ou endommagés. Désinstaller supprime {product} pour tous les utilisateurs de cet ordinateur.",
            "{product} ist installiert. Reparieren stellt fehlende oder beschädigte Dateien wieder her. Deinstallieren entfernt {product} für alle Benutzer dieses Computers.",
            "O {product} está instalado. Reparar repõe arquivos ausentes ou danificados. Desinstalar remove o {product} para todos os usuários deste computador.",
            "{product} установлен. Восстановление возвращает недостающие или поврежденные файлы. Удаление убирает {product} для всех пользователей этого компьютера.",
            "{product} è installato. Ripara ripristina i file mancanti o danneggiati. Disinstalla rimuove {product} per tutti gli utenti di questo computer.",
            "{product} đã được cài đặt. Sửa chữa sẽ khôi phục các tệp bị thiếu hoặc hỏng. Gỡ cài đặt sẽ xóa {product} đối với mọi người dùng của máy tính này.",
            "{product} sudah terpasang. Perbaiki mengembalikan file yang hilang atau rusak. Copot pemasangan menghapus {product} untuk semua pengguna komputer ini.",
            "{product} yüklü. Onar, eksik veya hasarlı dosyaları geri getirir. Kaldır, {product} programını bu bilgisayarın tüm kullanıcıları için kaldırır.").Replace("{product}", Title);

        /// <summary>What the user does next, with the command.</summary>
        public static string SuccessInstallText => Pick(
            "Open a new terminal and run {command}. It starts the kernel and says there what it does.",
            "새 터미널을 열고 {command}을 실행하세요. 커널을 켜고, 하는 일을 그 터미널에 표시합니다.",
            "新しいターミナルを開き、{command} を実行してください。カーネルが起動し、その動作がターミナルに表示されます。",
            "打开新的终端并运行 {command}。它会启动内核，并在终端中显示其工作。",
            "開啟新的終端機並執行 {command}。它會啟動核心，並在終端機中顯示其工作。",
            "Abra un terminal nuevo y ejecute {command}. Inicia el núcleo y muestra allí lo que hace.",
            "Ouvrez un nouveau terminal et exécutez {command}. Il démarre le noyau et y affiche ce qu'il fait.",
            "Öffnen Sie ein neues Terminal und führen Sie {command} aus. Es startet den Kernel und zeigt dort, was er tut.",
            "Abra um novo terminal e execute {command}. Ele inicia o kernel e mostra ali o que faz.",
            "Откройте новый терминал и выполните {command}. Команда запустит ядро и покажет там, что оно делает.",
            "Apri un nuovo terminale ed esegui {command}. Avvia il kernel e mostra lì ciò che fa.",
            "Mở một cửa sổ dòng lệnh mới và chạy {command}. Lệnh này khởi động nhân và hiển thị những gì nó làm.",
            "Buka terminal baru dan jalankan {command}. Perintah itu memulai kernel dan menampilkan apa yang dilakukannya.",
            "Yeni bir terminal açın ve {command} komutunu çalıştırın. Çekirdeği başlatır ve yaptıklarını orada gösterir.").Replace("{command}", Command);

        public static string UninstalledText => Pick(
            "The programs of {product} are removed for every user of this computer.",
            "이 컴퓨터의 모든 사용자에게서 {product}의 프로그램을 지웠습니다.",
            "このコンピューターのすべてのユーザーから {product} のプログラムを削除しました。",
            "已为这台计算机的所有用户删除 {product} 的程序。",
            "已為這台電腦的所有使用者移除 {product} 的程式。",
            "Los programas de {product} se han quitado para todos los usuarios de este equipo.",
            "Les programmes de {product} sont supprimés pour tous les utilisateurs de cet ordinateur.",
            "Die Programme von {product} sind für alle Benutzer dieses Computers entfernt.",
            "Os programas do {product} foram removidos para todos os usuários deste computador.",
            "Программы {product} удалены для всех пользователей этого компьютера.",
            "I programmi di {product} sono stati rimossi per tutti gli utenti di questo computer.",
            "Các chương trình của {product} đã được gỡ đối với mọi người dùng của máy tính này.",
            "Program {product} telah dihapus untuk semua pengguna komputer ini.",
            "{product} programları bu bilgisayarın tüm kullanıcıları için kaldırıldı.").Replace("{product}", Title);

        /// <summary>What is left of a user after a removal, and where.</summary>
        public static string KeptText => Pick(
            "What it made for you is still in {0}. Delete that folder if you do not need it.",
            "사용자를 위해 만든 것은 {0}에 남아 있습니다. 필요 없으면 그 폴더를 지우세요.",
            "ユーザーのために作成されたものは {0} に残っています。不要ならそのフォルダーを削除してください。",
            "为你创建的内容仍在 {0} 中。如果不需要，请删除该文件夹。",
            "為您建立的內容仍在 {0} 中。如果不需要，請刪除該資料夾。",
            "Lo que creó para usted sigue en {0}. Elimine esa carpeta si no la necesita.",
            "Ce qui a été créé pour vous reste dans {0}. Supprimez ce dossier si vous n'en avez pas besoin.",
            "Was für Sie angelegt wurde, ist weiterhin in {0}. Löschen Sie den Ordner, wenn Sie ihn nicht brauchen.",
            "O que foi criado para você continua em {0}. Exclua essa pasta se não precisar dela.",
            "То, что было создано для вас, осталось в {0}. Удалите эту папку, если она не нужна.",
            "Ciò che è stato creato per te è ancora in {0}. Elimina la cartella se non ti serve.",
            "Những gì được tạo cho bạn vẫn còn trong {0}. Hãy xóa thư mục đó nếu bạn không cần.",
            "Yang dibuat untuk Anda masih ada di {0}. Hapus folder itu jika tidak diperlukan.",
            "Sizin için oluşturulanlar hâlâ {0} içinde. Gerekmiyorsa o klasörü silin.");

        public static string HelpText => Pick(
            "/install | /repair | /uninstall\n    installs, repairs or removes {product}.\n/quiet, /passive\n    no screens, or only the progress.\n/norestart\n    never restarts the computer.\n/log <file>\n    writes the log there.",
            "/install | /repair | /uninstall\n    {product}를 설치, 복구, 제거합니다.\n/quiet, /passive\n    화면 없이, 또는 진행만 보이며 합니다.\n/norestart\n    컴퓨터를 다시 시작하지 않습니다.\n/log <파일>\n    로그를 쓸 곳을 정합니다.",
            "/install | /repair | /uninstall\n    {product} をインストール、修復、削除します。\n/quiet, /passive\n    画面なし、または進行状況だけを表示します。\n/norestart\n    コンピューターを再起動しません。\n/log <ファイル>\n    ログの出力先を設定します。",
            "/install | /repair | /uninstall\n    安装、修复或删除 {product}。\n/quiet, /passive\n    不显示界面，或只显示进度。\n/norestart\n    从不重新启动计算机。\n/log <文件>\n    将日志写入该文件。",
            "/install | /repair | /uninstall\n    安裝、修復或移除 {product}。\n/quiet, /passive\n    不顯示畫面，或只顯示進度。\n/norestart\n    一律不重新啟動電腦。\n/log <檔案>\n    將記錄寫入該檔案。",
            "/install | /repair | /uninstall\n    instala, repara o quita {product}.\n/quiet, /passive\n    sin pantallas, o solo el progreso.\n/norestart\n    nunca reinicia el equipo.\n/log <archivo>\n    escribe ahí el registro.",
            "/install | /repair | /uninstall\n    installe, répare ou supprime {product}.\n/quiet, /passive\n    sans écran, ou seulement la progression.\n/norestart\n    ne redémarre jamais l'ordinateur.\n/log <fichier>\n    y écrit le journal.",
            "/install | /repair | /uninstall\n    installiert, repariert oder entfernt {product}.\n/quiet, /passive\n    ohne Fenster oder nur mit Fortschritt.\n/norestart\n    startet den Computer nie neu.\n/log <Datei>\n    schreibt das Protokoll dorthin.",
            "/install | /repair | /uninstall\n    instala, repara ou remove o {product}.\n/quiet, /passive\n    sem telas, ou só com o progresso.\n/norestart\n    nunca reinicia o computador.\n/log <arquivo>\n    grava o log nesse arquivo.",
            "/install | /repair | /uninstall\n    устанавливает, восстанавливает или удаляет {product}.\n/quiet, /passive\n    без окон или только с ходом установки.\n/norestart\n    никогда не перезагружает компьютер.\n/log <файл>\n    записывает туда журнал.",
            "/install | /repair | /uninstall\n    installa, ripara o rimuove {product}.\n/quiet, /passive\n    senza schermate, o solo l'avanzamento.\n/norestart\n    non riavvia mai il computer.\n/log <file>\n    scrive lì il registro.",
            "/install | /repair | /uninstall\n    cài đặt, sửa chữa hoặc gỡ {product}.\n/quiet, /passive\n    không có màn hình, hoặc chỉ hiện tiến độ.\n/norestart\n    không bao giờ khởi động lại máy tính.\n/log <tệp>\n    ghi nhật ký vào đó.",
            "/install | /repair | /uninstall\n    memasang, memperbaiki, atau menghapus {product}.\n/quiet, /passive\n    tanpa layar, atau hanya kemajuannya.\n/norestart\n    tidak pernah memulai ulang komputer.\n/log <file>\n    menulis log ke sana.",
            "/install | /repair | /uninstall\n    {product} programını yükler, onarır veya kaldırır.\n/quiet, /passive\n    ekransız veya yalnızca ilerlemeyle.\n/norestart\n    bilgisayarı asla yeniden başlatmaz.\n/log <dosya>\n    günlüğü oraya yazar.").Replace("{product}", Title);
    }
}
