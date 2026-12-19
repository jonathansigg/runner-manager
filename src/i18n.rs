//! Backend texts (errors, progress lines) in the app's five languages. Every row has all five,
//! so a missing translation cannot compile. `{name}` is a placeholder filled by `trf`.

use std::sync::atomic::{AtomicUsize, Ordering};

pub const LANGS: [&str; 5] = ["de", "en", "es", "fr", "pt-BR"];

static LANG: AtomicUsize = AtomicUsize::new(1);

pub fn set_lang(code: &str) {
    if let Some(i) = LANGS.iter().position(|l| l.eq_ignore_ascii_case(code)) {
        LANG.store(i, Ordering::Relaxed);
    }
}

pub fn tr(key: &str) -> String {
    let i = LANG.load(Ordering::Relaxed);
    TEXTS.iter().find(|(k, _)| *k == key).map(|(_, v)| v[i].to_string()).unwrap_or_else(|| key.to_string())
}

pub fn trf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut s = tr(key);
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), &v.to_string());
    }
    s
}

// key, [de, en, es, fr, pt-BR]
const TEXTS: &[(&str, [&str; 5])] = &[
    ("sys.spawn_failed", ["{prog} konnte nicht gestartet werden: {e}", "Could not start {prog}: {e}", "No se pudo iniciar {prog}: {e}", "Impossible de démarrer {prog} : {e}", "Não foi possível iniciar {prog}: {e}"]),
    ("linux.no_service", ["Ein systemweiter Dienst wird unter Linux nicht unterstützt. Nutze \"Beim Anmelden\" (systemd-Benutzer-Unit) oder manuellen Start.", "A system-wide service is not supported on Linux. Use \"At sign-in\" (systemd user unit) or manual start.", "Un servicio de todo el sistema no está disponible en Linux. Usa \"Al iniciar sesión\" (unidad de usuario de systemd) o el inicio manual.", "Un service système n'est pas pris en charge sous Linux. Utilise \"À la connexion\" (unité utilisateur systemd) ou le démarrage manuel.", "Um serviço de sistema não é suportado no Linux. Use \"Ao entrar\" (unidade de usuário do systemd) ou início manual."]),
    ("linux.no_home", ["Das Home-Verzeichnis wurde nicht gefunden.", "The home directory was not found.", "No se encontró el directorio personal.", "Le dossier personnel est introuvable.", "A pasta pessoal não foi encontrada."]),
    ("linux.unsupported", ["Das gibt es unter Linux nicht.", "Not supported on Linux.", "No disponible en Linux.", "Non pris en charge sous Linux.", "Não suportado no Linux."]),
    ("sys.uac_cancelled", ["Die Administrator-Abfrage wurde abgebrochen.", "The administrator prompt was cancelled.", "Se canceló la solicitud de administrador.", "La demande d'administrateur a été annulée.", "A solicitação de administrador foi cancelada."]),
    ("logon.ok", ["Anmeldung erfolgreich – Benutzer und Passwort stimmen.", "Sign-in works – user and password are right.", "Inicio de sesión correcto: usuario y contraseña son válidos.", "Connexion réussie – utilisateur et mot de passe corrects.", "Login funcionou – usuário e senha estão corretos."]),
    ("logon.no_user", ["Bitte einen Benutzer angeben.", "Please enter a user.", "Indica un usuario.", "Indique un utilisateur.", "Informe um usuário."]),
    ("logon.wrong", ["Benutzer oder Passwort falsch. Bei einem Microsoft-Konto das Passwort des Kontos verwenden, nicht die PIN.", "Wrong user or password. For a Microsoft account use the account's password, not the PIN.", "Usuario o contraseña incorrectos. Con una cuenta Microsoft usa la contraseña de la cuenta, no el PIN.", "Utilisateur ou mot de passe incorrect. Pour un compte Microsoft, utilise le mot de passe du compte, pas le code PIN.", "Usuário ou senha incorretos. Em uma conta Microsoft, use a senha da conta, não o PIN."]),
    ("logon.restricted", ["Das Konto darf sich so nicht anmelden (z. B. weil es kein Passwort hat). Ein Dienst braucht ein Konto mit Passwort.", "The account may not sign in this way (e.g. because it has no password). A service needs an account with a password.", "La cuenta no puede iniciar sesión así (p. ej. porque no tiene contraseña). Un servicio necesita una cuenta con contraseña.", "Le compte ne peut pas se connecter ainsi (p. ex. parce qu'il n'a pas de mot de passe). Un service a besoin d'un compte avec mot de passe.", "A conta não pode entrar assim (ex.: porque não tem senha). Um serviço precisa de uma conta com senha."]),
    ("logon.expired", ["Das Passwort ist abgelaufen.", "The password has expired.", "La contraseña ha caducado.", "Le mot de passe a expiré.", "A senha expirou."]),
    ("logon.disabled", ["Das Konto ist deaktiviert.", "The account is disabled.", "La cuenta está deshabilitada.", "Le compte est désactivé.", "A conta está desativada."]),
    ("logon.locked", ["Das Konto ist gesperrt.", "The account is locked.", "La cuenta está bloqueada.", "Le compte est verrouillé.", "A conta está bloqueada."]),
    ("logon.failed", ["Anmeldung fehlgeschlagen (Fehler {code}).", "Sign-in failed (error {code}).", "El inicio de sesión falló (error {code}).", "La connexion a échoué (erreur {code}).", "O login falhou (erro {code})."]),
    ("sys.admin_failed", ["Der Administrator-Befehl ist fehlgeschlagen ({code}).", "The administrator command failed ({code}).", "El comando de administrador falló ({code}).", "La commande administrateur a échoué ({code}).", "O comando de administrador falhou ({code})."]),
    ("gh.need_admin", ["Für Runner und Variablen braucht es Admin-Rechte auf dem Repository/der Organisation.", "Runners and variables need admin rights on the repository/organization.", "Los runners y las variables requieren permisos de administrador en el repositorio/la organización.", "Les runners et les variables nécessitent les droits d'administrateur sur le dépôt/l'organisation.", "Runners e variáveis exigem direitos de administrador no repositório/na organização."]),
    ("gh.not_found_hint", ["Nicht gefunden – stimmt der Name, und hat dein GitHub-Konto Admin-Rechte?", "Not found – is the name right, and does your GitHub account have admin rights?", "No encontrado: ¿es correcto el nombre y tu cuenta de GitHub tiene permisos de administrador?", "Introuvable – le nom est-il correct et ton compte GitHub a-t-il les droits d'administrateur ?", "Não encontrado – o nome está certo e sua conta do GitHub tem direitos de administrador?"]),
    ("gh.failed", ["gh ist fehlgeschlagen ({code})", "gh failed ({code})", "gh falló ({code})", "gh a échoué ({code})", "gh falhou ({code})"]),
    ("gh.missing", ["Die GitHub CLI (gh) wurde nicht gefunden. Installieren: winget install --id GitHub.cli -e, danach: gh auth login", "The GitHub CLI (gh) was not found. Install it: winget install --id GitHub.cli -e, then: gh auth login", "No se encontró GitHub CLI (gh). Instálala: winget install --id GitHub.cli -e y luego: gh auth login", "GitHub CLI (gh) est introuvable. Installe-la : winget install --id GitHub.cli -e, puis : gh auth login", "O GitHub CLI (gh) não foi encontrado. Instale: winget install --id GitHub.cli -e e depois: gh auth login"]),
    ("gh.bad_answer", ["Unerwartete Antwort von GitHub: {e}", "Unexpected answer from GitHub: {e}", "Respuesta inesperada de GitHub: {e}", "Réponse inattendue de GitHub : {e}", "Resposta inesperada do GitHub: {e}"]),
    ("gh.no_token", ["GitHub hat kein Token geliefert.", "GitHub returned no token.", "GitHub no devolvió ningún token.", "GitHub n'a renvoyé aucun jeton.", "O GitHub não retornou nenhum token."]),
    ("run.not_registered", ["Dieser Runner ist nicht registriert.", "This runner is not registered.", "Este runner no está registrado.", "Ce runner n'est pas enregistré.", "Este runner não está registrado."]),
    ("run.already_running", ["Läuft bereits.", "Already running.", "Ya está en ejecución.", "Déjà en cours d'exécution.", "Já está em execução."]),
    ("run.service_started", ["Dienst {name} gestartet.", "Service {name} started.", "Servicio {name} iniciado.", "Service {name} démarré.", "Serviço {name} iniciado."]),
    ("run.service_stopped", ["Dienst {name} gestoppt.", "Service {name} stopped.", "Servicio {name} detenido.", "Service {name} arrêté.", "Serviço {name} parado."]),
    ("run.started_task", ["Gestartet (Aufgabe bei Anmeldung).", "Started (sign-in task).", "Iniciado (tarea al iniciar sesión).", "Démarré (tâche à la connexion).", "Iniciado (tarefa ao entrar)."]),
    ("run.started_hidden", ["Gestartet (im Hintergrund).", "Started (in the background).", "Iniciado (en segundo plano).", "Démarré (en arrière-plan).", "Iniciado (em segundo plano)."]),
    ("run.stopped", ["Gestoppt.", "Stopped.", "Detenido.", "Arrêté.", "Parado."]),
    ("run.spawn_failed", ["Runner konnte nicht gestartet werden: {e}", "Could not start the runner: {e}", "No se pudo iniciar el runner: {e}", "Impossible de démarrer le runner : {e}", "Não foi possível iniciar o runner: {e}"]),
    ("run.no_scope", ["Der Runner hat kein Repository/keine Organisation.", "The runner has no repository/organization.", "El runner no tiene repositorio/organización.", "Le runner n'a pas de dépôt/d'organisation.", "O runner não tem repositório/organização."]),
    ("run.file_missing", ["{path} fehlt.", "{path} is missing.", "Falta {path}.", "{path} est manquant.", "{path} está faltando."]),
    ("run.need_user", ["Bitte ein Benutzerkonto angeben.", "Please enter a user account.", "Indica una cuenta de usuario.", "Indique un compte utilisateur.", "Informe uma conta de usuário."]),
    ("run.svc_account_failed", ["Dienstkonto konnte nicht gesetzt werden (Fehler {code}).", "Could not set the service account (error {code}).", "No se pudo establecer la cuenta del servicio (error {code}).", "Impossible de définir le compte du service (erreur {code}).", "Não foi possível definir a conta do serviço (erro {code})."]),
    ("run.mode_service", ["Als Windows-Dienst {name} eingerichtet.", "Set up as Windows service {name}.", "Configurado como servicio de Windows {name}.", "Configuré comme service Windows {name}.", "Configurado como serviço do Windows {name}."]),
    ("run.mode_logon", ["Startet nun bei jeder Anmeldung.", "Now starts at every sign-in.", "Ahora se inicia en cada inicio de sesión.", "Démarre désormais à chaque connexion.", "Agora inicia a cada entrada no Windows."]),
    ("run.mode_manual", ["Wird nur noch von Hand gestartet.", "Now only starts by hand.", "Ahora solo se inicia manualmente.", "Ne démarre désormais que manuellement.", "Agora só inicia manualmente."]),
    ("run.config_failed", ["config.cmd ist fehlgeschlagen ({code}).", "config.cmd failed ({code}).", "config.cmd falló ({code}).", "config.cmd a échoué ({code}).", "config.cmd falhou ({code})."]),
    ("run.p_reg_token", ["Hole ein Registrierungs-Token von GitHub …", "Getting a registration token from GitHub …", "Obteniendo un token de registro de GitHub …", "Obtention d'un jeton d'enregistrement auprès de GitHub …", "Obtendo um token de registro do GitHub …"]),
    ("run.p_registering", ["Registriere den Runner (config.cmd) …", "Registering the runner (config.cmd) …", "Registrando el runner (config.cmd) …", "Enregistrement du runner (config.cmd) …", "Registrando o runner (config.cmd) …"]),
    ("run.p_remove_token", ["Hole ein Entfernungs-Token von GitHub …", "Getting a removal token from GitHub …", "Obteniendo un token de eliminación de GitHub …", "Obtention d'un jeton de suppression auprès de GitHub …", "Obtendo um token de remoção do GitHub …"]),
    ("run.p_unregistering", ["Melde den Runner ab (config.cmd remove) …", "Unregistering the runner (config.cmd remove) …", "Dando de baja el runner (config.cmd remove) …", "Désinscription du runner (config.cmd remove) …", "Cancelando o registro do runner (config.cmd remove) …"]),
    ("pkg.no_asset", ["Kein Windows-x64-Paket im neuesten Runner-Release gefunden.", "No Windows x64 package in the latest runner release.", "No hay paquete de Windows x64 en la última versión del runner.", "Aucun paquet Windows x64 dans la dernière version du runner.", "Nenhum pacote Windows x64 na versão mais recente do runner."]),
    ("pkg.bad_url", ["Unerwartete Download-Adresse.", "Unexpected download address.", "Dirección de descarga inesperada.", "Adresse de téléchargement inattendue.", "Endereço de download inesperado."]),
    ("pkg.already", ["Runner {version} ist schon heruntergeladen.", "Runner {version} is already downloaded.", "El runner {version} ya está descargado.", "Le runner {version} est déjà téléchargé.", "O runner {version} já foi baixado."]),
    ("pkg.downloading", ["Lade Runner {version} herunter ({mb} MB) …", "Downloading runner {version} ({mb} MB) …", "Descargando el runner {version} ({mb} MB) …", "Téléchargement du runner {version} ({mb} Mo) …", "Baixando o runner {version} ({mb} MB) …"]),
    ("pkg.dl_failed", ["Download fehlgeschlagen: {e}", "Download failed: {e}", "La descarga falló: {e}", "Échec du téléchargement : {e}", "Falha no download: {e}"]),
    ("pkg.dl_aborted", ["Download abgebrochen: {e}", "Download aborted: {e}", "Descarga interrumpida: {e}", "Téléchargement interrompu : {e}", "Download interrompido: {e}"]),
    ("pkg.dl_done", ["Download fertig.", "Download finished.", "Descarga terminada.", "Téléchargement terminé.", "Download concluído."]),
    ("pkg.extracting", ["Entpacke {file} …", "Extracting {file} …", "Extrayendo {file} …", "Extraction de {file} …", "Extraindo {file} …"]),
    ("pkg.corrupt", ["Runner-Paket beschädigt: {e}", "Runner package is damaged: {e}", "Paquete del runner dañado: {e}", "Paquet du runner endommagé : {e}", "Pacote do runner danificado: {e}"]),
    ("create.need_scope", ["Bitte ein Repository oder eine Organisation wählen.", "Please choose a repository or an organization.", "Elige un repositorio o una organización.", "Choisis un dépôt ou une organisation.", "Escolha um repositório ou uma organização."]),
    ("create.bad_scope", ["'{path}' ist kein gültiges Repository (owner/name) bzw. keine gültige Organisation.", "'{path}' is not a valid repository (owner/name) or organization.", "'{path}' no es un repositorio (owner/name) ni una organización válidos.", "'{path}' n'est pas un dépôt (owner/name) ou une organisation valide.", "'{path}' não é um repositório (owner/name) ou organização válidos."]),
    ("create.bad_name", ["Der Name darf nur Buchstaben, Ziffern, - _ und . enthalten (max. 64 Zeichen).", "The name may only contain letters, digits, - _ and . (max. 64 characters).", "El nombre solo puede contener letras, dígitos, - _ y . (máx. 64 caracteres).", "Le nom ne peut contenir que des lettres, des chiffres, - _ et . (64 caractères max.).", "O nome só pode conter letras, dígitos, - _ e . (máx. 64 caracteres)."]),
    ("create.bad_folder", ["Der Ordnername darf nur Buchstaben, Ziffern, - _ und . enthalten.", "The folder name may only contain letters, digits, - _ and .", "El nombre de la carpeta solo puede contener letras, dígitos, - _ y .", "Le nom du dossier ne peut contenir que des lettres, des chiffres, - _ et .", "O nome da pasta só pode conter letras, dígitos, - _ e ."]),
    ("create.folder_exists", ["Der Ordner {path} existiert schon.", "The folder {path} already exists.", "La carpeta {path} ya existe.", "Le dossier {path} existe déjà.", "A pasta {path} já existe."]),
    ("create.p_cleanup", ["Fehler – räume den neuen Ordner wieder weg …", "Error – removing the new folder again …", "Error: eliminando de nuevo la carpeta nueva …", "Erreur – suppression du nouveau dossier …", "Erro – removendo a pasta nova …"]),
    ("create.p_registered", ["Registriert.", "Registered.", "Registrado.", "Enregistré.", "Registrado."]),
    ("create.done", ["Runner {name} wurde erstellt.", "Runner {name} was created.", "Se creó el runner {name}.", "Le runner {name} a été créé.", "O runner {name} foi criado."]),
    ("edit.need_password", ["Der Dienst läuft unter einem Benutzerkonto: bitte dessen Passwort angeben, damit der Dienst neu eingerichtet werden kann.", "The service runs under a user account: please enter its password so the service can be set up again.", "El servicio se ejecuta con una cuenta de usuario: indica su contraseña para poder volver a configurarlo.", "Le service s'exécute sous un compte utilisateur : indique son mot de passe pour pouvoir le reconfigurer.", "O serviço roda com uma conta de usuário: informe a senha dela para que o serviço possa ser configurado de novo."]),
    ("edit.p_stopping", ["Stoppe den Runner …", "Stopping the runner …", "Deteniendo el runner …", "Arrêt du runner …", "Parando o runner …"]),
    ("edit.unregistered_now", ["{e}\n\nDer Runner ist jetzt abgemeldet. Bitte erneut speichern oder den Runner löschen und neu erstellen.", "{e}\n\nThe runner is now unregistered. Please save again, or delete the runner and create it anew.", "{e}\n\nEl runner ya no está registrado. Guarda de nuevo o elimina el runner y créalo otra vez.", "{e}\n\nLe runner n'est plus enregistré. Enregistre à nouveau, ou supprime le runner et recrée-le.", "{e}\n\nO runner não está mais registrado. Salve de novo ou exclua o runner e crie-o outra vez."]),
    ("edit.done", ["Runner {name} neu registriert.", "Runner {name} registered again.", "Runner {name} registrado de nuevo.", "Runner {name} réenregistré.", "Runner {name} registrado novamente."]),
    ("del.p_teardown", ["Stoppe den Runner und entferne Autostart/Dienst …", "Stopping the runner and removing autostart/service …", "Deteniendo el runner y quitando el inicio automático/servicio …", "Arrêt du runner et suppression du démarrage automatique/service …", "Parando o runner e removendo a inicialização automática/serviço …"]),
    ("del.force_hint", ["{e}\n\nMit „Trotzdem löschen“ wird der Runner auf GitHub direkt entfernt.", "{e}\n\nWith “Delete anyway” the runner is removed on GitHub directly.", "{e}\n\nCon «Eliminar de todos modos» el runner se quita directamente en GitHub.", "{e}\n\nAvec « Supprimer quand même », le runner est retiré directement sur GitHub.", "{e}\n\nCom “Excluir mesmo assim” o runner é removido direto no GitHub."]),
    ("del.p_remove_failed", ["config.cmd remove fehlgeschlagen: {e}", "config.cmd remove failed: {e}", "config.cmd remove falló: {e}", "config.cmd remove a échoué : {e}", "config.cmd remove falhou: {e}"]),
    ("del.p_api", ["Entferne den Runner direkt auf GitHub …", "Removing the runner on GitHub directly …", "Quitando el runner directamente en GitHub …", "Retrait du runner directement sur GitHub …", "Removendo o runner direto no GitHub …"]),
    ("del.p_api_ok", ["Auf GitHub entfernt.", "Removed on GitHub.", "Quitado en GitHub.", "Retiré sur GitHub.", "Removido no GitHub."]),
    ("del.p_api_failed", ["Auf GitHub nicht entfernt: {e}", "Not removed on GitHub: {e}", "No se quitó en GitHub: {e}", "Non retiré sur GitHub : {e}", "Não removido no GitHub: {e}"]),
    ("del.p_deleting", ["Lösche {path} …", "Deleting {path} …", "Eliminando {path} …", "Suppression de {path} …", "Excluindo {path} …"]),
    ("del.folder_failed", ["Der Ordner konnte nicht ganz gelöscht werden: {e}", "The folder could not be deleted completely: {e}", "No se pudo eliminar la carpeta por completo: {e}", "Le dossier n'a pas pu être entièrement supprimé : {e}", "Não foi possível excluir a pasta por completo: {e}"]),
    ("del.done", ["Runner {name} wurde gelöscht.", "Runner {name} was deleted.", "Se eliminó el runner {name}.", "Le runner {name} a été supprimé.", "O runner {name} foi excluído."]),
    ("reg.done", ["Runner {name} registriert.", "Runner {name} registered.", "Runner {name} registrado.", "Runner {name} enregistré.", "Runner {name} registrado."]),
    ("env.bad_key", ["'{key}' ist kein gültiger Variablenname.", "'{key}' is not a valid variable name.", "'{key}' no es un nombre de variable válido.", "'{key}' n'est pas un nom de variable valide.", "'{key}' não é um nome de variável válido."]),
    ("env.newline", ["Der Wert von {key} darf keinen Zeilenumbruch enthalten.", "The value of {key} must not contain a line break.", "El valor de {key} no puede contener saltos de línea.", "La valeur de {key} ne doit pas contenir de saut de ligne.", "O valor de {key} não pode conter quebra de linha."]),
    ("vars.bad_name", ["Namen: nur Buchstaben, Ziffern und _, nicht mit einer Ziffer oder GITHUB_ beginnen.", "Names: letters, digits and _ only, not starting with a digit or GITHUB_.", "Nombres: solo letras, dígitos y _, sin empezar por un dígito ni por GITHUB_.", "Noms : lettres, chiffres et _ uniquement, sans commencer par un chiffre ni par GITHUB_.", "Nomes: apenas letras, dígitos e _, sem começar com dígito ou GITHUB_."]),
    ("common.bad_name", ["Ungültiger Name.", "Invalid name.", "Nombre no válido.", "Nom invalide.", "Nome inválido."]),
    ("common.bad_file", ["Ungültiger Dateiname.", "Invalid file name.", "Nombre de archivo no válido.", "Nom de fichier invalide.", "Nome de arquivo inválido."]),
    ("common.error", ["Fehler", "Error", "Error", "Erreur", "Erro"]),
    ("main.busy", ["Es läuft schon ein Vorgang. Bitte warten, bis er fertig ist.", "Another job is running. Please wait until it is done.", "Ya hay una operación en curso. Espera a que termine.", "Une opération est déjà en cours. Attends qu'elle se termine.", "Já há uma operação em andamento. Aguarde até que termine."]),
    ("main.bad_folder", ["Ungültiger Ordnername.", "Invalid folder name.", "Nombre de carpeta no válido.", "Nom de dossier invalide.", "Nome de pasta inválido."]),
    ("main.not_runner_dir", ["{path} ist kein Runner-Ordner.", "{path} is not a runner folder.", "{path} no es una carpeta de runner.", "{path} n'est pas un dossier de runner.", "{path} não é uma pasta de runner."]),
    ("main.only_github", ["Nur GitHub-Adressen.", "GitHub addresses only.", "Solo direcciones de GitHub.", "Adresses GitHub uniquement.", "Apenas endereços do GitHub."]),
    ("cfg.need_root", ["Bitte einen Runner-Ordner angeben.", "Please enter a runner folder.", "Indica una carpeta de runners.", "Indique un dossier de runners.", "Informe uma pasta de runners."]),
    ("cfg.root_absolute", ["Der Runner-Ordner muss ein vollständiger Pfad sein (z. B. C:\\actions-runner).", "The runner folder must be a full path (e.g. C:\\actions-runner).", "La carpeta de runners debe ser una ruta completa (p. ej. C:\\actions-runner).", "Le dossier des runners doit être un chemin complet (p. ex. C:\\actions-runner).", "A pasta de runners deve ser um caminho completo (ex.: C:\\actions-runner)."]),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(s: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            let Some(j) = rest[i..].find('}') else { break };
            v.push(rest[i + 1..i + j].to_string());
            rest = &rest[i + j + 1..];
        }
        v.sort();
        v
    }

    #[test]
    fn keys_unique_and_placeholders_match() {
        let mut seen = std::collections::HashSet::new();
        for (k, v) in TEXTS {
            assert!(seen.insert(*k), "duplicate key {k}");
            let p = placeholders(v[0]);
            for (i, s) in v.iter().enumerate() {
                assert!(!s.is_empty(), "{k} empty in {}", LANGS[i]);
                assert_eq!(placeholders(s), p, "{k}: placeholders differ in {}", LANGS[i]);
            }
        }
    }

    #[test]
    fn every_used_key_exists() {
        let keys: std::collections::HashSet<&str> = TEXTS.iter().map(|(k, _)| *k).collect();
        for f in ["sys.rs", "gh.rs", "runners.rs", "main.rs", "logs.rs", "vars.rs"] {
            let src = std::fs::read_to_string(format!("{}/src/{f}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            for call in ["tr(\"", "trf(\""] {
                for part in src.split(call).skip(1) {
                    let key = &part[..part.find('"').unwrap()];
                    assert!(keys.contains(key), "{f}: unknown text key {key}");
                }
            }
        }
    }

    fn ui_file(name: &str) -> String {
        std::fs::read_to_string(format!("{}/ui/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// ui/i18n.js: `"key": ["de", "en", "es", "fr", "pt-BR"],` one per line.
    fn ui_rows() -> std::collections::HashMap<String, Vec<String>> {
        let mut rows = std::collections::HashMap::new();
        for line in ui_file("i18n.js").lines() {
            let l = line.trim();
            if !l.starts_with('"') || !l.contains("\": [") {
                continue;
            }
            let (k, rest) = l.split_once("\": ").unwrap_or_else(|| panic!("bad row: {l}"));
            let arr: Vec<String> = serde_json::from_str(rest.trim_end_matches(',')).unwrap_or_else(|e| panic!("{k}: {e}"));
            assert!(rows.insert(k[1..].to_string(), arr).is_none(), "duplicate UI key {k}");
        }
        rows
    }

    #[test]
    fn ui_rows_complete() {
        let rows = ui_rows();
        assert!(rows.len() > 200);
        for (k, v) in &rows {
            assert_eq!(v.len(), 5, "{k}: needs 5 languages");
            let p = placeholders(&v[0]);
            for (i, s) in v.iter().enumerate() {
                assert!(!s.trim().is_empty(), "{k} empty in {}", LANGS[i]);
                assert_eq!(placeholders(s), p, "{k}: placeholders differ in {}", LANGS[i]);
            }
        }
    }

    #[test]
    fn ui_keys_used_exist() {
        let rows = ui_rows();
        let spaces: std::collections::HashSet<&str> = rows.keys().map(|k| k.split('.').next().unwrap()).collect();
        let mut used: Vec<String> = Vec::new();
        for f in ["app.js", "index.html"] {
            let src = ui_file(f);
            for part in src.split('"').skip(1).step_by(2) {
                if let Some((ns, rest)) = part.split_once('.') {
                    if spaces.contains(ns) && !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
                        used.push(part.to_string());
                    }
                }
            }
        }
        // keys app.js builds from parts
        for m in ["manual", "logon", "service"] {
            used.push(format!("mode.{m}"));
            used.push(format!("mode.{m}_desc"));
        }
        for t in ["overview", "logs", "edit", "env"] {
            used.push(format!("tab.{t}"));
        }
        for k in ["job", "console", "runner", "worker", "other"] {
            used.push(format!("logs.kind_{k}"));
        }
        for k in &used {
            assert!(rows.contains_key(k), "UI key {k} has no texts in ui/i18n.js");
        }
    }

    #[test]
    fn fills_placeholders() {
        set_lang("en");
        assert_eq!(trf("run.service_started", &[("name", &"x")]), "Service x started.");
        set_lang("de");
        assert_eq!(tr("run.stopped"), "Gestoppt.");
        assert_eq!(tr("no.such.key"), "no.such.key");
        set_lang("en");
    }
}
