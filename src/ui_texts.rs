//! The interface texts in the app's five languages. Every row has all five, so a missing
//! translation cannot compile. `{name}` is a placeholder filled by `tf`. Texts are plain; keys
//! ending in _html only keep the name they had in the old web UI.

use crate::i18n;

/// Code and native name, in the order of the texts (the same as `i18n::LANGS`).
pub const LANGS: [(&str, &str); 5] =
    [("de", "Deutsch"), ("en", "English"), ("es", "Español"), ("fr", "Français"), ("pt-BR", "Português (Brasil)")];

/// The current language. `i18n::set_lang` changes it, for these and the backend texts.
pub fn lang() -> &'static str {
    LANGS[i18n::lang_index()].0
}

/// A system language tag (de-CH, pt-PT, fr) to one of ours; English otherwise.
pub fn pick_lang(tag: &str) -> &'static str {
    let base = tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    LANGS.iter().map(|(c, _)| *c).find(|c| c.split('-').next() == Some(base.as_str())).unwrap_or("en")
}

pub fn t(key: &str) -> String {
    i18n::find(TEXTS, key)
}

/// `t` with placeholders: `tf("op.create", &[("name", &name)])`.
pub fn tf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut s = t(key);
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), &v.to_string());
    }
    s
}

// key, [de, en, es, fr, pt-BR]
#[rustfmt::skip]
pub(crate) const TEXTS: &[(&str, [&str; 5])] = &[
    ("common.cancel", ["Abbrechen", "Cancel", "Cancelar", "Annuler", "Cancelar"]),
    ("common.close", ["Schliessen", "Close", "Cerrar", "Fermer", "Fechar"]),
    ("common.ok", ["OK", "OK", "Aceptar", "OK", "OK"]),
    ("common.save", ["Speichern", "Save", "Guardar", "Enregistrer", "Salvar"]),

    ("nav.runners", ["Runner", "Runners", "Runners", "Runners", "Runners"]),
    ("nav.vars", ["Variablen & Secrets", "Variables & secrets", "Variables y secretos", "Variables et secrets", "Variáveis e segredos"]),
    ("nav.look", ["Aussehen", "Appearance", "Apariencia", "Apparence", "Aparência"]),
    ("nav.settings", ["Einstellungen", "Settings", "Ajustes", "Paramètres", "Configurações"]),

    ("act.add", ["Hinzufügen", "Add", "Añadir", "Ajouter", "Adicionar"]),
    ("act.back", ["Zurück", "Back", "Atrás", "Retour", "Voltar"]),
    ("act.check", ["Prüfen", "Check", "Comprobar", "Vérifier", "Verificar"]),
    ("act.continue_anyway", ["Trotzdem fortfahren", "Continue anyway", "Continuar de todos modos", "Continuer quand même", "Continuar mesmo assim"]),
    ("act.delete", ["Löschen", "Delete", "Eliminar", "Supprimer", "Excluir"]),
    ("act.delete_dots", ["Löschen …", "Delete …", "Eliminar …", "Supprimer …", "Excluir …"]),
    ("act.load", ["Laden", "Load", "Cargar", "Charger", "Carregar"]),
    ("act.more", ["Mehr", "More", "Más", "Plus", "Mais"]),
    ("act.new_runner", ["Neuer Runner", "New runner", "Nuevo runner", "Nouveau runner", "Novo runner"]),
    ("act.on_github", ["Auf GitHub", "On GitHub", "En GitHub", "Sur GitHub", "No GitHub"]),
    ("act.open", ["Öffnen", "Open", "Abrir", "Ouvrir", "Abrir"]),
    ("act.open_folder", ["Ordner öffnen", "Open folder", "Abrir carpeta", "Ouvrir le dossier", "Abrir pasta"]),
    ("act.open_github", ["Auf GitHub öffnen", "Open on GitHub", "Abrir en GitHub", "Ouvrir sur GitHub", "Abrir no GitHub"]),
    ("act.recheck", ["Erneut prüfen", "Check again", "Volver a comprobar", "Vérifier à nouveau", "Verificar de novo"]),
    ("act.refresh", ["Aktualisieren", "Refresh", "Actualizar", "Actualiser", "Atualizar"]),
    ("act.register", ["Registrieren", "Register", "Registrar", "Enregistrer", "Registrar"]),
    ("act.register_now", ["Jetzt registrieren", "Register now", "Registrar ahora", "Enregistrer maintenant", "Registrar agora"]),
    ("act.reload", ["Neu laden", "Reload", "Recargar", "Recharger", "Recarregar"]),
    ("act.remove", ["Entfernen", "Remove", "Quitar", "Retirer", "Remover"]),
    ("act.restart", ["Neu starten", "Restart", "Reiniciar", "Redémarrer", "Reiniciar"]),
    ("act.start", ["Starten", "Start", "Iniciar", "Démarrer", "Iniciar"]),
    ("act.stop", ["Stoppen", "Stop", "Detener", "Arrêter", "Parar"]),
    ("act.stop_anyway", ["Trotzdem stoppen", "Stop anyway", "Detener de todos modos", "Arrêter quand même", "Parar mesmo assim"]),

    ("busy.restarting", ["Startet neu …", "Restarting …", "Reiniciando …", "Redémarrage …", "Reiniciando …"]),
    ("busy.setting_up", ["Richte ein …", "Setting up …", "Configurando …", "Configuration …", "Configurando …"]),
    ("busy.starting", ["Startet …", "Starting …", "Iniciando …", "Démarrage …", "Iniciando …"]),
    ("busy.stopping", ["Stoppt …", "Stopping …", "Deteniendo …", "Arrêt …", "Parando …"]),

    ("col.changed", ["Geändert", "Changed", "Modificado", "Modifié", "Alterado"]),
    ("col.labels", ["Labels", "Labels", "Etiquetas", "Étiquettes", "Rótulos"]),
    ("col.name", ["Name", "Name", "Nombre", "Nom", "Nome"]),
    ("col.scope", ["Repository / Organisation", "Repository / organization", "Repositorio / organización", "Dépôt / organisation", "Repositório / organização"]),
    ("col.status", ["Status", "Status", "Estado", "État", "Status"]),
    ("col.value", ["Wert", "Value", "Valor", "Valeur", "Valor"]),
    ("col.visibility", ["Sichtbarkeit", "Visibility", "Visibilidad", "Visibilité", "Visibilidade"]),

    ("create.expert", ["Expertenmodus: Ordner selbst festlegen", "Expert mode: set the folder yourself", "Modo experto: elegir la carpeta manualmente", "Mode expert : choisir le dossier soi-même", "Modo especialista: definir a pasta manualmente"]),

    ("look.sub", ["Änderungen gelten sofort und werden gespeichert.", "Changes apply at once and are saved.", "Los cambios se aplican al momento y se guardan.", "Les changements s'appliquent aussitôt et sont enregistrés.", "As alterações valem na hora e são salvas."]),
    ("look.mode", ["Hell oder dunkel", "Light or dark", "Claro u oscuro", "Clair ou sombre", "Claro ou escuro"]),
    ("look.auto", ["Auto", "Auto", "Auto", "Auto", "Auto"]),
    ("look.light", ["Hell", "Light", "Claro", "Clair", "Claro"]),
    ("look.dark", ["Dunkel", "Dark", "Oscuro", "Sombre", "Escuro"]),
    ("look.wallpaper", ["Hintergrund", "Wallpaper", "Fondo", "Fond d'écran", "Papel de parede"]),
    ("look.image_hint", ["Pfad zu einem Bild, oder ein Bild ins Fenster ziehen", "Path to an image, or drop an image on the window", "Ruta de una imagen, o arrastra una imagen a la ventana", "Chemin d'une image, ou déposez une image sur la fenêtre", "Caminho de uma imagem, ou solte uma imagem na janela"]),
    ("look.image_use", ["Übernehmen", "Use", "Usar", "Utiliser", "Usar"]),
    ("look.tint", ["Glas: klar bis getönt", "Glass: clear to tinted", "Cristal: claro a tintado", "Verre : clair à teinté", "Vidro: claro a tingido"]),
    ("look.lab", ["Material-Labor", "Material Lab", "Laboratorio de material", "Labo de matière", "Laboratório de material"]),
    ("look.lab_on", ["Material-Labor eingeblendet.", "Material Lab shown.", "Laboratorio de material visible.", "Labo de matière affiché.", "Laboratório de material visível."]),
    ("look.lab_off", ["Material-Labor ausgeblendet.", "Material Lab hidden.", "Laboratorio de material oculto.", "Labo de matière masqué.", "Laboratório de material oculto."]),
    ("look.controls", ["Knöpfe", "Buttons", "Botones", "Boutons", "Botões"]),
    ("look.panels", ["Flächen", "Panels", "Paneles", "Panneaux", "Painéis"]),
    ("look.thumbs", ["Regler", "Sliders", "Deslizadores", "Curseurs", "Controles"]),
    ("look.controls_hint", ["Knöpfe und Auswahlfelder", "Buttons and drop-downs", "Botones y listas desplegables", "Boutons et listes déroulantes", "Botões e listas suspensas"]),
    ("look.panels_hint", ["Seitenleiste, Dialoge und Menüs", "Sidebar, dialogs and menus", "Barra lateral, diálogos y menús", "Barre latérale, dialogues et menus", "Barra lateral, diálogos e menus"]),
    ("look.thumbs_hint", ["Regler und Schalter, während man sie hält", "Sliders and switches while they are held", "Deslizadores e interruptores mientras se mantienen pulsados", "Curseurs et interrupteurs pendant l'appui", "Controles e interruptores enquanto são pressionados"]),
    ("look.lens", ["Zieh mich", "Drag me", "Arrástrame", "Glissez-moi", "Arraste-me"]),
    ("look.lens_size", ["Linsengrösse", "Lens size", "Tamaño de la lente", "Taille de la lentille", "Tamanho da lente"]),
    ("look.share", ["Einstellungen exportieren und importieren", "Export and import settings", "Exportar e importar ajustes", "Exporter et importer les réglages", "Exportar e importar configurações"]),
    ("look.share_sub", ["Alles auf dieser Seite als Text (JSON), zum Weitergeben oder Sichern.", "Everything on this page as text (JSON), to pass on or keep.", "Todo lo de esta página como texto (JSON), para compartir o guardar.", "Tout ce qui est sur cette page sous forme de texte (JSON), à partager ou à garder.", "Tudo desta página como texto (JSON), para compartilhar ou guardar."]),
    ("look.export", ["Einstellungen exportieren", "Export settings", "Exportar ajustes", "Exporter les réglages", "Exportar configurações"]),
    ("look.import", ["Importieren", "Import", "Importar", "Importer", "Importar"]),
    ("look.import_hint", ["Exportierten Text hier einfügen", "Paste an exported text here", "Pega aquí un texto exportado", "Collez ici un texte exporté", "Cole aqui um texto exportado"]),
    ("look.reset", ["Zurücksetzen", "Reset", "Restablecer", "Réinitialiser", "Redefinir"]),
    ("look.reset_title", ["Aussehen zurücksetzen?", "Reset the appearance?", "¿Restablecer la apariencia?", "Réinitialiser l'apparence ?", "Redefinir a aparência?"]),
    ("look.reset_text", ["Alles auf dieser Seite bekommt wieder die Standardwerte.", "Everything on this page goes back to its defaults.", "Todo lo de esta página vuelve a sus valores predeterminados.", "Tout ce qui est sur cette page reprend ses valeurs par défaut.", "Tudo desta página volta aos valores padrão."]),
    ("look.copied", ["Einstellungen in die Zwischenablage kopiert.", "Settings copied to the clipboard.", "Ajustes copiados al portapapeles.", "Réglages copiés dans le presse-papiers.", "Configurações copiadas para a área de transferência."]),
    ("look.imported", ["Aussehen übernommen.", "Appearance applied.", "Apariencia aplicada.", "Apparence appliquée.", "Aparência aplicada."]),
    ("look.import_bad", ["Das sind keine exportierten Einstellungen: {error}", "These are not exported settings: {error}", "Esto no son ajustes exportados: {error}", "Ce ne sont pas des réglages exportés : {error}", "Isto não são configurações exportadas: {error}"]),

    ("wall.ribbons", ["Bänder", "Ribbons", "Cintas", "Rubans", "Fitas"]),
    ("wall.mesh", ["Farbwolken", "Color clouds", "Nubes de color", "Nuages de couleur", "Nuvens de cor"]),
    ("wall.dunes", ["Dünen", "Dunes", "Dunas", "Dunes", "Dunas"]),
    ("wall.plain", ["Schlicht", "Plain", "Liso", "Uni", "Liso"]),
    ("wall.image", ["Eigenes Bild", "Own image", "Imagen propia", "Image personnelle", "Imagem própria"]),

    ("glass.refraction", ["Brechung", "Refraction", "Refracción", "Réfraction", "Refração"]),
    ("glass.depth", ["Tiefe", "Depth", "Profundidad", "Profondeur", "Profundidade"]),
    ("glass.outer_ring", ["Aussenring", "Outer ring", "Anillo exterior", "Anneau extérieur", "Anel externo"]),
    ("glass.dispersion", ["Farbzerlegung", "Dispersion", "Dispersión", "Dispersion", "Dispersão"]),
    ("glass.blur", ["Unschärfe", "Blur", "Desenfoque", "Flou", "Desfoque"]),
    ("glass.magnify", ["Vergrösserung", "Magnify", "Aumento", "Grossissement", "Ampliação"]),
    ("glass.saturation", ["Sättigung", "Saturation", "Saturación", "Saturation", "Saturação"]),
    ("glass.light_floor", ["Grundhelle (hell)", "Light floor", "Base (claro)", "Base (clair)", "Base (claro)"]),
    ("glass.dark_floor", ["Grundhelle (dunkel)", "Dark floor", "Base (oscuro)", "Base (sombre)", "Base (escuro)"]),
    ("glass.rim", ["Lichtkante", "Rim", "Borde de luz", "Liseré", "Borda de luz"]),
    ("glass.rim_width", ["Kantenbreite", "Rim width", "Ancho del borde", "Largeur du liseré", "Largura da borda"]),
    ("glass.dark_edge", ["Dunkle Kante", "Dark edge", "Borde oscuro", "Bord sombre", "Borda escura"]),
    ("glass.light_spill", ["Streulicht", "Light spill", "Luz difusa", "Lumière diffuse", "Luz difusa"]),
    ("glass.inner_glow", ["Inneres Leuchten", "Inner glow", "Brillo interior", "Lueur interne", "Brilho interno"]),
    ("glass.inner_shade", ["Innerer Schatten", "Inner shade", "Sombra interior", "Ombre interne", "Sombra interna"]),
    ("glass.shadow", ["Schatten", "Shadow", "Sombra", "Ombre", "Sombra"]),
    ("glass.shadow_color", ["Schattenfarbe", "Shadow color", "Color de sombra", "Couleur de l'ombre", "Cor da sombra"]),
    ("glass.shadow_size", ["Schattengrösse", "Shadow size", "Tamaño de sombra", "Taille de l'ombre", "Tamanho da sombra"]),
    ("glass.liquidity", ["Flüssigkeit", "Liquidity", "Liquidez", "Fluidité", "Fluidez"]),

    ("list.filter", ["Repository filtern", "Filter by repository", "Filtrar por repositorio", "Filtrer par dépôt", "Filtrar por repositório"]),
    ("list.fold", ["Ein-/ausklappen", "Collapse/expand", "Contraer/expandir", "Réduire/développer", "Recolher/expandir"]),
    ("list.all", ["Alle", "All", "Todos", "Tous", "Todos"]),
    ("list.no_scope", ["Ohne Repository", "No repository", "Sin repositorio", "Sans dépôt", "Sem repositório"]),

    ("create.advanced", ["Erweitert", "Advanced", "Avanzado", "Avancé", "Avançado"]),
    ("create.go", ["Erstellen", "Create", "Crear", "Créer", "Criar"]),
    ("create.group", ["Runner-Gruppe (nur Organisation)", "Runner group (organization only)", "Grupo de runners (solo organización)", "Groupe de runners (organisation uniquement)", "Grupo de runners (só organização)"]),
    ("create.labels_hint_html", ["Zusätzlich zu den Standard-Labels self-hosted, Windows, X64. Workflows wählen den Runner mit runs-on: [self-hosted, dein-label].", "In addition to the default labels self-hosted, Windows, X64. Workflows pick the runner with runs-on: [self-hosted, your-label].", "Además de las etiquetas predeterminadas self-hosted, Windows, X64. Los workflows eligen el runner con runs-on: [self-hosted, tu-etiqueta].", "En plus des étiquettes par défaut self-hosted, Windows, X64. Les workflows choisissent le runner avec runs-on: [self-hosted, ton-étiquette].", "Além dos rótulos padrão self-hosted, Windows, X64. Os workflows escolhem o runner com runs-on: [self-hosted, seu-rotulo]."]),
    ("create.name", ["Runner-Name", "Runner name", "Nombre del runner", "Nom du runner", "Nome do runner"]),
    ("create.name_hint", ["So erscheint er auf GitHub.", "How it appears on GitHub.", "Así aparece en GitHub.", "Le nom affiché sur GitHub.", "Como ele aparece no GitHub."]),
    ("create.need_scope", ["Bitte ein Repository oder eine Organisation angeben.", "Please enter a repository or an organization.", "Indica un repositorio o una organización.", "Indique un dépôt ou une organisation.", "Informe um repositório ou uma organização."]),
    ("create.pkg_download", ["Runner-Paket: wird von GitHub heruntergeladen (~100 MB)", "Runner package: downloaded from GitHub (~100 MB)", "Paquete del runner: se descarga de GitHub (~100 MB)", "Paquet du runner : téléchargé depuis GitHub (~100 Mo)", "Pacote do runner: baixado do GitHub (~100 MB)"]),
    ("create.pkg_local_html", ["Runner-Paket: {file} (lokal)", "Runner package: {file} (local)", "Paquete del runner: {file} (local)", "Paquet du runner : {file} (local)", "Pacote do runner: {file} (local)"]),
    ("create.start_now", ["Gleich starten", "Start right away", "Iniciar enseguida", "Démarrer tout de suite", "Iniciar logo"]),
    ("create.title", ["Neuer Runner", "New runner", "Nuevo runner", "Nouveau runner", "Novo runner"]),

    ("del.busy", ["Der Runner arbeitet gerade an einem Job – dieser wird abgebrochen.", "The runner is working on a job right now – it will be cancelled.", "El runner está ejecutando un job ahora mismo; se cancelará.", "Le runner exécute un job en ce moment – il sera annulé.", "O runner está executando um job agora – ele será cancelado."]),
    ("del.force", ["Trotzdem löschen, wenn die Abmeldung fehlschlägt", "Delete anyway if unregistering fails", "Eliminar de todos modos si falla la baja", "Supprimer quand même si la désinscription échoue", "Excluir mesmo assim se o cancelamento do registro falhar"]),
    ("del.force_hint", ["Entfernt den Runner dann direkt über die GitHub-API.", "Then removes the runner through the GitHub API directly.", "En ese caso quita el runner directamente con la API de GitHub.", "Retire alors le runner directement via l'API GitHub.", "Nesse caso remove o runner direto pela API do GitHub."]),
    ("del.keep", ["Ordner behalten", "Keep the folder", "Conservar la carpeta", "Garder le dossier", "Manter a pasta"]),
    ("del.keep_hint", ["Nur abmelden; der Ordner (mit _work und Logs) bleibt.", "Only unregister; the folder (with _work and logs) stays.", "Solo dar de baja; la carpeta (con _work y los logs) se conserva.", "Désinscrire seulement ; le dossier (avec _work et les journaux) reste.", "Só cancelar o registro; a pasta (com _work e os logs) fica."]),
    ("del.text_html", ["Der Runner wird gestoppt, {what}bei GitHub abgemeldet und der Ordner {dir} gelöscht.", "The runner is stopped, {what}unregistered from GitHub and the folder {dir} is deleted.", "El runner se detiene, {what}se da de baja en GitHub y se elimina la carpeta {dir}.", "Le runner est arrêté, {what}désinscrit de GitHub et le dossier {dir} est supprimé.", "O runner é parado, {what}tem o registro cancelado no GitHub e a pasta {dir} é excluída."]),
    ("del.title", ["{name} löschen", "Delete {name}", "Eliminar {name}", "Supprimer {name}", "Excluir {name}"]),
    ("del.what_service", ["der Windows-Dienst entfernt (Administrator-Abfrage), ", "its Windows service removed (administrator prompt), ", "se quita su servicio de Windows (solicitud de administrador), ", "son service Windows est retiré (demande d'administrateur), ", "o serviço do Windows é removido (solicitação de administrador), "]),
    ("del.what_task", ["der Autostart entfernt, ", "its autostart removed, ", "se quita su inicio automático, ", "son démarrage automatique est retiré, ", "a inicialização automática é removida, "]),

    ("edit.apply_mode", ["Start-Art übernehmen", "Apply start mode", "Aplicar modo de inicio", "Appliquer le mode de démarrage", "Aplicar modo de inicialização"]),
    ("edit.confirm_text_html", ["{old} wird gestoppt, bei GitHub abgemeldet und als {name} neu angemeldet. Ein laufender Job wird abgebrochen.", "{old} is stopped, unregistered from GitHub and registered again as {name}. A running job is cancelled.", "{old} se detiene, se da de baja en GitHub y se registra de nuevo como {name}. Un job en curso se cancela.", "{old} est arrêté, désinscrit de GitHub et réenregistré sous le nom {name}. Un job en cours est annulé.", "{old} é parado, tem o registro cancelado no GitHub e é registrado de novo como {name}. Um job em andamento é cancelado."]),
    ("edit.confirm_text_running_html", ["{old} wird gestoppt, bei GitHub abgemeldet, als {name} neu angemeldet und danach wieder gestartet. Ein laufender Job wird abgebrochen.", "{old} is stopped, unregistered from GitHub, registered again as {name} and then started again. A running job is cancelled.", "{old} se detiene, se da de baja en GitHub, se registra de nuevo como {name} y luego se vuelve a iniciar. Un job en curso se cancela.", "{old} est arrêté, désinscrit de GitHub, réenregistré sous le nom {name} puis redémarré. Un job en cours est annulé.", "{old} é parado, tem o registro cancelado no GitHub, é registrado de novo como {name} e depois iniciado outra vez. Um job em andamento é cancelado."]),
    ("edit.confirm_title", ["Runner neu registrieren?", "Register the runner again?", "¿Registrar el runner de nuevo?", "Réenregistrer le runner ?", "Registrar o runner de novo?"]),
    ("edit.delete_sub", ["Meldet ihn bei GitHub ab, entfernt Autostart/Dienst und löscht den Ordner.", "Unregisters it from GitHub, removes autostart/service and deletes the folder.", "Lo da de baja en GitHub, quita el inicio automático/servicio y elimina la carpeta.", "Le désinscrit de GitHub, retire le démarrage automatique/service et supprime le dossier.", "Cancela o registro no GitHub, remove a inicialização automática/serviço e exclui a pasta."]),
    ("edit.delete_title", ["Runner löschen", "Delete runner", "Eliminar runner", "Supprimer le runner", "Excluir runner"]),
    ("edit.group_default", ["Standard", "default", "predeterminado", "par défaut", "padrão"]),
    ("edit.groups_loading", ["Lade Gruppen …", "Loading groups …", "Cargando grupos …", "Chargement des groupes …", "Carregando grupos …"]),
    ("edit.labels_not_registered", ["Der Runner ist auf GitHub nicht (mehr) registriert.", "The runner is not registered on GitHub (any more).", "El runner (ya) no está registrado en GitHub.", "Le runner n'est pas (plus) enregistré sur GitHub.", "O runner não está (mais) registrado no GitHub."]),
    ("edit.labels_sub", ["Ändern sich sofort auf GitHub, ohne Neustart.", "Change on GitHub right away, without a restart.", "Cambian en GitHub al instante, sin reiniciar.", "Changent immédiatement sur GitHub, sans redémarrage.", "Mudam no GitHub na hora, sem reiniciar."]),
    ("edit.labels_waiting", ["Warte auf GitHub …", "Waiting for GitHub …", "Esperando a GitHub …", "En attente de GitHub …", "Aguardando o GitHub …"]),
    ("edit.mode_current", ["Aktuell: {mode}", "Now: {mode}", "Actual: {mode}", "Actuel : {mode}", "Atual: {mode}"]),
    ("edit.move", ["Verschieben", "Move", "Mover", "Déplacer", "Mover"]),
    ("edit.reg_sub", ["GitHub kann Runner nicht umbenennen: der Runner wird dafür ab- und neu angemeldet (dauert ~20 s).", "GitHub cannot rename runners: the runner is unregistered and registered again for it (takes ~20 s).", "GitHub no puede renombrar runners: para ello el runner se da de baja y se registra de nuevo (tarda ~20 s).", "GitHub ne peut pas renommer les runners : le runner est désinscrit puis réenregistré (environ 20 s).", "O GitHub não renomeia runners: para isso o runner tem o registro cancelado e é registrado de novo (leva ~20 s)."]),
    ("edit.reg_title", ["Name & Registrierung", "Name & registration", "Nombre y registro", "Nom et enregistrement", "Nome e registro"]),
    ("edit.reregister", ["Neu registrieren", "Register again", "Registrar de nuevo", "Réenregistrer", "Registrar de novo"]),
    ("edit.save_labels", ["Labels speichern", "Save labels", "Guardar etiquetas", "Enregistrer les étiquettes", "Salvar rótulos"]),
    ("edit.start_after", ["Danach starten", "Start afterwards", "Iniciar después", "Démarrer ensuite", "Iniciar depois"]),
    ("edit.svc_password", ["Passwort des Dienstkontos ({account})", "Password of the service account ({account})", "Contraseña de la cuenta del servicio ({account})", "Mot de passe du compte du service ({account})", "Senha da conta do serviço ({account})"]),
    ("edit.svc_password_hint", ["Der Dienst wird mit dem neuen Namen neu eingerichtet.", "The service is set up again with the new name.", "El servicio se vuelve a configurar con el nombre nuevo.", "Le service est reconfiguré avec le nouveau nom.", "O serviço é configurado de novo com o nome novo."]),
    ("edit.unregistered", ["Dieser Ordner ist nicht registriert.", "This folder is not registered.", "Esta carpeta no está registrada.", "Ce dossier n'est pas enregistré.", "Esta pasta não está registrada."]),
    ("edit.work_hint", ["Relativ zum Runner-Ordner oder ein vollständiger Pfad.", "Relative to the runner folder, or a full path.", "Relativa a la carpeta del runner o una ruta completa.", "Relatif au dossier du runner, ou un chemin complet.", "Relativa à pasta do runner ou um caminho completo."]),

    ("env.add", ["Variable", "Variable", "Variable", "Variable", "Variável"]),
    ("env.examples_html", ["Beispiele: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=D:\\toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=C:\\scripts\\cleanup.ps1. Für Variablen, die Workflows über vars.NAME lesen, siehe „Variablen & Secrets“.", "Examples: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=D:\\toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=C:\\scripts\\cleanup.ps1. For variables that workflows read through vars.NAME, see “Variables & secrets”.", "Ejemplos: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=D:\\toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=C:\\scripts\\cleanup.ps1. Para variables que los workflows leen con vars.NAME, consulta «Variables y secretos».", "Exemples : LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=D:\\toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=C:\\scripts\\cleanup.ps1. Pour les variables que les workflows lisent via vars.NAME, voir « Variables et secrets ».", "Exemplos: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=D:\\toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=C:\\scripts\\cleanup.ps1. Para variáveis que os workflows leem via vars.NAME, veja “Variáveis e segredos”."]),
    ("env.examples_html.linux", ["Beispiele: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=/opt/toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/scripts/cleanup.sh. Für Variablen, die Workflows über vars.NAME lesen, siehe „Variablen & Secrets“.", "Examples: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=/opt/toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/scripts/cleanup.sh. For variables that workflows read through vars.NAME, see “Variables & secrets”.", "Ejemplos: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=/opt/toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/scripts/cleanup.sh. Para variables que los workflows leen con vars.NAME, consulta «Variables y secretos».", "Exemples : LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=/opt/toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/scripts/cleanup.sh. Pour les variables que les workflows lisent via vars.NAME, voir « Variables et secrets ».", "Exemplos: LANG=en_US.UTF-8, RUNNER_TOOL_CACHE=/opt/toolcache, ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/scripts/cleanup.sh. Para variáveis que os workflows leem via vars.NAME, veja “Variáveis e segredos”."]),
    ("env.save_restart", ["Speichern & neu starten", "Save & restart", "Guardar y reiniciar", "Enregistrer et redémarrer", "Salvar e reiniciar"]),
    ("env.sub", ["Datei {path} – gilt für alle Jobs dieses Runners. Wirkt nach einem Neustart.", "File {path} – applies to every job of this runner. Takes effect after a restart.", "Archivo {path}: se aplica a todos los jobs de este runner. Surte efecto tras reiniciar.", "Fichier {path} – s'applique à tous les jobs de ce runner. Prend effet après un redémarrage.", "Arquivo {path} – vale para todos os jobs deste runner. Vale após reiniciar."]),
    ("env.title", ["Umgebungsvariablen des Runners", "The runner's environment variables", "Variables de entorno del runner", "Variables d'environnement du runner", "Variáveis de ambiente do runner"]),
    ("env.value", ["Wert", "Value", "Valor", "Valeur", "Valor"]),

    ("gh.missing_html", ["Die GitHub CLI (gh) fehlt. Installieren: winget install --id GitHub.cli -e, danach gh auth login.", "The GitHub CLI (gh) is missing. Install it: winget install --id GitHub.cli -e, then gh auth login.", "Falta GitHub CLI (gh). Instálala: winget install --id GitHub.cli -e y luego gh auth login.", "GitHub CLI (gh) est absente. Installe-la : winget install --id GitHub.cli -e, puis gh auth login.", "O GitHub CLI (gh) está faltando. Instale: winget install --id GitHub.cli -e e depois gh auth login."]),
    ("gh.not_installed", ["gh fehlt", "gh missing", "falta gh", "gh absent", "gh ausente"]),
    ("gh.not_signed_in", ["gh nicht angemeldet", "gh not signed in", "gh sin sesión", "gh non connecté", "gh sem login"]),
    ("gh.not_signed_in_html", ["Die GitHub CLI ist nicht angemeldet. Öffne ein Terminal und führe gh auth login aus.", "The GitHub CLI is not signed in. Open a terminal and run gh auth login.", "GitHub CLI no tiene sesión iniciada. Abre una terminal y ejecuta gh auth login.", "GitHub CLI n'est pas connectée. Ouvre un terminal et exécute gh auth login.", "O GitHub CLI não está conectado. Abra um terminal e execute gh auth login."]),
    ("gh.signed_in_as", ["Angemeldet als {login}", "Signed in as {login}", "Sesión iniciada como {login}", "Connecté en tant que {login}", "Conectado como {login}"]),

    ("labels.custom", ["eigenes Label", "custom label", "etiqueta propia", "étiquette personnalisée", "rótulo próprio"]),
    ("labels.default", ["Standard-Label", "default label", "etiqueta predeterminada", "étiquette par défaut", "rótulo padrão"]),
    ("labels.default_fixed", ["Standard-Label (fest)", "default label (fixed)", "etiqueta predeterminada (fija)", "étiquette par défaut (fixe)", "rótulo padrão (fixo)"]),
    ("labels.loading", ["Labels werden geladen …", "Loading labels …", "Cargando etiquetas …", "Chargement des étiquettes …", "Carregando rótulos …"]),
    ("labels.new", ["Neues Label", "New label", "Etiqueta nueva", "Nouvelle étiquette", "Rótulo novo"]),
    ("labels.placeholder", ["Label eingeben, Enter …", "Type a label, Enter …", "Escribe una etiqueta, Intro …", "Saisis une étiquette, Entrée …", "Digite um rótulo, Enter …"]),
    ("labels.remove", ["{name} entfernen", "Remove {name}", "Quitar {name}", "Retirer {name}", "Remover {name}"]),
    ("labels.title", ["Labels von {name}", "Labels of {name}", "Etiquetas de {name}", "Étiquettes de {name}", "Rótulos de {name}"]),

    ("list.empty_text", ["Erstelle den ersten Runner – er wird heruntergeladen, registriert und gestartet.", "Create the first runner – it is downloaded, registered and started.", "Crea el primer runner: se descarga, se registra y se inicia.", "Crée le premier runner – il est téléchargé, enregistré et démarré.", "Crie o primeiro runner – ele é baixado, registrado e iniciado."]),
    ("list.empty_title", ["Noch keine Runner in {root}", "No runners in {root} yet", "Aún no hay runners en {root}", "Aucun runner dans {root} pour l'instant", "Ainda não há runners em {root}"]),
    ("list.loading", ["Lese Runner …", "Reading runners …", "Leyendo runners …", "Lecture des runners …", "Lendo runners …"]),
    ("list.sub", ["{root} · {count} Runner · {running} laufen", "{root} · {count} runners · {running} running", "{root} · {count} runners · {running} en ejecución", "{root} · {count} runners · {running} en cours", "{root} · {count} runners · {running} em execução"]),

    ("logs.bottom", ["Ans Ende", "To the end", "Al final", "Aller à la fin", "Ir para o fim"]),
    ("logs.filter", ["Filtern …", "Filter …", "Filtrar …", "Filtrer …", "Filtrar …"]),
    ("logs.kind_console", ["Konsole", "Console", "Consola", "Console", "Console"]),
    ("logs.kind_job", ["Aktueller Job – Schritte", "Current job – steps", "Job actual: pasos", "Job en cours – étapes", "Job atual – etapas"]),
    ("logs.kind_other", ["Weitere", "Other", "Otros", "Autres", "Outros"]),
    ("logs.kind_runner", ["Runner (Listener)", "Runner (listener)", "Runner (listener)", "Runner (listener)", "Runner (listener)"]),
    ("logs.kind_worker", ["Jobs (Worker)", "Jobs (worker)", "Jobs (worker)", "Jobs (worker)", "Jobs (worker)"]),
    ("logs.live", ["Live", "Live", "En vivo", "En direct", "Ao vivo"]),
    ("logs.loading", ["Lade …", "Loading …", "Cargando …", "Chargement …", "Carregando …"]),
    ("logs.none", ["Noch keine Logs (_diag ist leer).", "No logs yet (_diag is empty).", "Aún no hay logs (_diag está vacía).", "Pas encore de journaux (_diag est vide).", "Ainda não há logs (_diag está vazia)."]),
    ("logs.tail", ["nur das Ende", "end only", "solo el final", "fin seulement", "só o final"]),
    ("logs.wrap", ["Umbruch", "Wrap", "Ajustar", "Retour à la ligne", "Quebrar linhas"]),

    ("mode.logon", ["Bei Anmeldung", "At sign-in", "Al iniciar sesión", "À la connexion", "Ao entrar"]),
    ("mode.logon_desc", ["Startet unsichtbar, sobald du dich bei Windows anmeldest. Sieht deine Tools (z. B. cargo).", "Starts hidden as soon as you sign in to Windows. Sees your tools (e.g. cargo).", "Se inicia oculto en cuanto inicias sesión en Windows. Ve tus herramientas (p. ej. cargo).", "Démarre en arrière-plan dès que tu te connectes à Windows. Voit tes outils (p. ex. cargo).", "Inicia oculto assim que você entra no Windows. Enxerga suas ferramentas (ex.: cargo)."]),
    ("mode.logon_desc.linux", ["Startet unsichtbar, sobald du dich anmeldest (systemd-Benutzer-Unit). Sieht deine Tools (z. B. cargo).", "Starts hidden as soon as you sign in (systemd user unit). Sees your tools (e.g. cargo).", "Se inicia oculto en cuanto inicias sesión (unidad de usuario de systemd). Ve tus herramientas (p. ej. cargo).", "Démarre en arrière-plan dès que tu te connectes (unité utilisateur systemd). Voit tes outils (p. ex. cargo).", "Inicia oculto assim que você entra (unidade de usuário do systemd). Enxerga suas ferramentas (ex.: cargo)."]),
    ("mode.manual", ["Manuell", "Manual", "Manual", "Manuel", "Manual"]),
    ("mode.manual_desc", ["Startet nur, wenn du ihn hier startest. Läuft unsichtbar im Hintergrund.", "Only starts when you start it here. Runs hidden in the background.", "Solo se inicia cuando lo inicias aquí. Se ejecuta oculto en segundo plano.", "Ne démarre que lorsque tu le démarres ici. Tourne en arrière-plan, sans fenêtre.", "Só inicia quando você o inicia aqui. Roda oculto em segundo plano."]),
    ("mode.service", ["Windows-Dienst", "Windows service", "Servicio de Windows", "Service Windows", "Serviço do Windows"]),
    ("mode.service_desc", ["Läuft auch ohne Anmeldung, ab dem Systemstart. Braucht Administrator-Rechte.", "Runs from system start, even without anyone signed in. Needs administrator rights.", "Se ejecuta desde el arranque, aunque nadie haya iniciado sesión. Requiere permisos de administrador.", "Tourne dès le démarrage du système, même sans session ouverte. Nécessite les droits d'administrateur.", "Roda desde a inicialização do sistema, mesmo sem ninguém conectado. Exige direitos de administrador."]),

    ("op.create", ["Runner {name} erstellen", "Create runner {name}", "Crear el runner {name}", "Créer le runner {name}", "Criar o runner {name}"]),
    ("op.delete", ["{name} löschen", "Delete {name}", "Eliminar {name}", "Supprimer {name}", "Excluir {name}"]),
    ("op.done", ["Fertig.", "Done.", "Hecho.", "Terminé.", "Concluído."]),
    ("op.download", ["Runner-Paket herunterladen", "Download runner package", "Descargar paquete del runner", "Télécharger le paquet du runner", "Baixar pacote do runner"]),
    ("op.failed", ["Fehlgeschlagen", "Failed", "Error", "Échec", "Falhou"]),
    ("op.register", ["{folder} registrieren", "Register {folder}", "Registrar {folder}", "Enregistrer {folder}", "Registrar {folder}"]),
    ("op.reregister", ["{name} neu registrieren", "Register {name} again", "Registrar {name} de nuevo", "Réenregistrer {name}", "Registrar {name} de novo"]),
    ("op.running", ["Läuft …", "Running …", "En curso …", "En cours …", "Em andamento …"]),

    ("opt.ephemeral", ["Ephemer", "Ephemeral", "Efímero", "Éphémère", "Efêmero"]),
    ("opt.ephemeral_hint", ["Nimmt genau einen Job an und meldet sich danach ab.", "Takes exactly one job and unregisters afterwards.", "Acepta exactamente un job y luego se da de baja.", "Accepte exactement un job puis se désinscrit.", "Aceita exatamente um job e depois cancela o registro."]),
    ("opt.no_default_labels", ["Ohne Standard-Labels", "Without default labels", "Sin etiquetas predeterminadas", "Sans étiquettes par défaut", "Sem rótulos padrão"]),
    ("opt.no_default_labels_hint", ["Nur deine eigenen Labels (kein self-hosted/Windows/X64).", "Only your own labels (no self-hosted/Windows/X64).", "Solo tus etiquetas (sin self-hosted/Windows/X64).", "Uniquement tes étiquettes (pas de self-hosted/Windows/X64).", "Só seus rótulos (sem self-hosted/Windows/X64)."]),
    ("opt.no_update", ["Auto-Update aus", "Auto-update off", "Actualización automática desactivada", "Mise à jour automatique désactivée", "Atualização automática desligada"]),
    ("opt.no_update_hint", ["Der Runner aktualisiert sich nicht selbst (GitHub verlangt trotzdem eine aktuelle Version).", "The runner does not update itself (GitHub still requires a recent version).", "El runner no se actualiza solo (GitHub sigue exigiendo una versión reciente).", "Le runner ne se met pas à jour lui-même (GitHub exige quand même une version récente).", "O runner não se atualiza sozinho (o GitHub ainda exige uma versão recente)."]),
    ("opt.replace", ["Gleichnamigen Runner ersetzen", "Replace a runner with the same name", "Reemplazar un runner con el mismo nombre", "Remplacer un runner du même nom", "Substituir runner com o mesmo nome"]),
    ("opt.replace_hint", ["Falls auf GitHub schon ein Runner mit diesem Namen existiert.", "In case a runner with this name already exists on GitHub.", "Por si ya existe un runner con este nombre en GitHub.", "Au cas où un runner de ce nom existe déjà sur GitHub.", "Caso já exista um runner com este nome no GitHub."]),

    ("ov.account", ["Dienstkonto", "Service account", "Cuenta del servicio", "Compte du service", "Conta do serviço"]),
    ("ov.delayed", ["verzögert", "delayed", "retrasado", "différé", "atrasado"]),
    ("ov.ephemeral", ["Ephemer", "Ephemeral", "Efímero", "Éphémère", "Efêmero"]),
    ("ov.ephemeral_yes", ["ja – nimmt genau einen Job an", "yes – takes exactly one job", "sí: acepta exactamente un job", "oui – accepte exactement un job", "sim – aceita exatamente um job"]),
    ("ov.folder", ["Ordner", "Folder", "Carpeta", "Dossier", "Pasta"]),
    ("ov.gh_status", ["Status auf GitHub", "Status on GitHub", "Estado en GitHub", "État sur GitHub", "Status no GitHub"]),
    ("ov.group", ["Runner-Gruppe", "Runner group", "Grupo de runners", "Groupe de runners", "Grupo de runners"]),
    ("ov.id", ["Runner-ID", "Runner ID", "ID del runner", "ID du runner", "ID do runner"]),
    ("ov.in_service", ["im Dienst (nur als Administrator sichtbar)", "inside the service (visible to administrators only)", "dentro del servicio (solo visible para administradores)", "dans le service (visible uniquement par les administrateurs)", "dentro do serviço (visível só para administradores)"]),
    ("ov.loading", ["wird geladen …", "loading …", "cargando …", "chargement …", "carregando …"]),
    ("ov.no_update", ["Auto-Update aus", "auto-update off", "actualización automática desactivada", "mise à jour automatique désactivée", "atualização automática desligada"]),
    ("ov.none", ["keine", "none", "ninguno", "aucun", "nenhum"]),
    ("ov.not_found", ["nicht gefunden (auf GitHub entfernt?)", "not found (removed on GitHub?)", "no encontrado (¿quitado en GitHub?)", "introuvable (retiré sur GitHub ?)", "não encontrado (removido no GitHub?)"]),
    ("ov.old_task", ["alte Aufgabe ohne Konsolen-Log – „Bei Anmeldung“ erneut übernehmen, um sie zu ersetzen", "old task without console log – apply “At sign-in” again to replace it", "tarea antigua sin log de consola: vuelve a aplicar «Al iniciar sesión» para reemplazarla", "ancienne tâche sans journal console – réappliquer « À la connexion » pour la remplacer", "tarefa antiga sem log do console – aplique “Ao entrar” de novo para substituí-la"]),
    ("ov.processes", ["Prozesse", "Processes", "Procesos", "Processus", "Processos"]),
    ("ov.runner", ["Runner", "Runner", "Runner", "Runner", "Runner"]),
    ("ov.service", ["Dienst", "Service", "Servicio", "Service", "Serviço"]),
    ("ov.service_state", ["Dienst-Status", "Service status", "Estado del servicio", "État du service", "Status do serviço"]),
    ("ov.start", ["Start", "Start", "Inicio", "Démarrage", "Início"]),
    ("ov.start_mode", ["Start-Art", "Start mode", "Modo de inicio", "Mode de démarrage", "Modo de inicialização"]),
    ("ov.task", ["Aufgabe", "Task", "Tarea", "Tâche", "Tarefa"]),
    ("ov.task.linux", ["systemd-Unit", "systemd unit", "Unidad de systemd", "Unité systemd", "Unidade do systemd"]),
    ("ov.task_state", ["Aufgaben-Status", "Task status", "Estado de la tarea", "État de la tâche", "Status da tarefa"]),
    ("ov.task_state.linux", ["Unit-Status", "Unit status", "Estado de la unidad", "État de l'unité", "Status da unidade"]),
    ("ov.this_pc", ["Auf diesem PC", "On this PC", "En este PC", "Sur ce PC", "Neste PC"]),
    ("ov.version", ["Version", "Version", "Versión", "Version", "Versão"]),
    ("ov.work", ["Arbeitsordner", "Work folder", "Carpeta de trabajo", "Dossier de travail", "Pasta de trabalho"]),

    ("register.title", ["{folder} registrieren", "Register {folder}", "Registrar {folder}", "Enregistrer {folder}", "Registrar {folder}"]),

    ("remote.delete_text_html", ["{name} wird aus {scope} entfernt. Läuft er noch irgendwo, kann er sich danach nicht mehr verbinden.", "{name} is removed from {scope}. If it still runs somewhere, it can no longer connect afterwards.", "{name} se quita de {scope}. Si aún se ejecuta en algún sitio, ya no podrá conectarse.", "{name} est retiré de {scope}. S'il tourne encore quelque part, il ne pourra plus se connecter.", "{name} é removido de {scope}. Se ainda estiver rodando em algum lugar, não poderá mais se conectar."]),
    ("remote.delete_title", ["Runner von GitHub entfernen?", "Remove the runner from GitHub?", "¿Quitar el runner de GitHub?", "Retirer le runner de GitHub ?", "Remover o runner do GitHub?"]),
    ("remote.sub", ["Registrierte Runner ohne Ordner auf diesem PC (andere Rechner oder gelöschte Ordner)", "Registered runners without a folder on this PC (other machines or deleted folders)", "Runners registrados sin carpeta en este PC (otros equipos o carpetas eliminadas)", "Runners enregistrés sans dossier sur ce PC (autres machines ou dossiers supprimés)", "Runners registrados sem pasta neste PC (outras máquinas ou pastas excluídas)"]),
    ("remote.title", ["Nur auf GitHub", "Only on GitHub", "Solo en GitHub", "Uniquement sur GitHub", "Só no GitHub"]),

    ("scope.admin_hint", ["Du brauchst Admin-Rechte auf dem Repository bzw. der Organisation.", "You need admin rights on the repository or organization.", "Necesitas permisos de administrador en el repositorio o la organización.", "Il te faut les droits d'administrateur sur le dépôt ou l'organisation.", "Você precisa de direitos de administrador no repositório ou na organização."]),
    ("scope.loading", ["Lade Repositories von GitHub …", "Loading repositories from GitHub …", "Cargando repositorios de GitHub …", "Chargement des dépôts depuis GitHub …", "Carregando repositórios do GitHub …"]),
    ("scope.org", ["Organisation", "Organization", "Organización", "Organisation", "Organização"]),
    ("scope.org_ph", ["organisation", "organization", "organización", "organisation", "organização"]),
    ("scope.register_for", ["Registrieren für", "Register for", "Registrar para", "Enregistrer pour", "Registrar para"]),
    ("scope.repo", ["Repository", "Repository", "Repositorio", "Dépôt", "Repositório"]),
    ("scope.repo_ph", ["owner/repository", "owner/repository", "owner/repositorio", "propriétaire/dépôt", "owner/repositório"]),

    ("set.admin", ["Administrator", "Administrator", "Administrador", "Administrateur", "Administrador"]),
    ("set.admin_hint", ["Windows-Dienste einrichten, starten und stoppen fragt jeweils nach Administrator-Rechten. Als Administrator gestartet entfällt das.", "Setting up, starting and stopping Windows services asks for administrator rights each time. Started as administrator, it doesn't.", "Configurar, iniciar y detener servicios de Windows pide permisos de administrador cada vez. Si la inicias como administrador, no.", "Configurer, démarrer et arrêter des services Windows demande à chaque fois les droits d'administrateur. Lancée en administrateur, plus de demande.", "Configurar, iniciar e parar serviços do Windows pede direitos de administrador toda vez. Iniciado como administrador, não pede."]),
    ("set.about", ["Über", "About", "Acerca de", "À propos", "Sobre"]),
    ("set.ai_disclaimer", ["Diese App wurde mit starker Hilfe eines KI-Programmierassistenten (Claude) geschrieben und von einem Menschen geprüft und getestet. Sie ändert Runner, Windows-Dienste und GitHub-Einstellungen – prüfe wichtige Änderungen und nutze sie auf eigene Verantwortung.", "This app was written with heavy help from an AI coding assistant (Claude) and reviewed and tested by a human. It changes runners, Windows services and GitHub settings – check important changes and use it at your own risk.", "Esta aplicación se escribió con mucha ayuda de un asistente de programación con IA (Claude) y una persona la revisó y probó. Modifica runners, servicios de Windows y ajustes de GitHub: revisa los cambios importantes y úsala bajo tu propia responsabilidad.", "Cette application a été écrite avec l'aide importante d'un assistant de programmation IA (Claude), puis relue et testée par un humain. Elle modifie des runners, des services Windows et des paramètres GitHub – vérifie les changements importants et utilise-la à tes propres risques.", "Este app foi escrito com muita ajuda de um assistente de programação com IA (Claude) e revisado e testado por uma pessoa. Ele altera runners, serviços do Windows e configurações do GitHub – confira as mudanças importantes e use por sua conta e risco."]),
    ("set.ai_disclaimer.linux", ["Diese App wurde mit starker Hilfe eines KI-Programmierassistenten (Claude) geschrieben und von einem Menschen geprüft und getestet. Sie ändert Runner, systemd-Units und GitHub-Einstellungen – prüfe wichtige Änderungen und nutze sie auf eigene Verantwortung.", "This app was written with heavy help from an AI coding assistant (Claude) and reviewed and tested by a human. It changes runners, systemd units and GitHub settings – check important changes and use it at your own risk.", "Esta aplicación se escribió con mucha ayuda de un asistente de programación con IA (Claude) y una persona la revisó y probó. Modifica runners, unidades de systemd y ajustes de GitHub: revisa los cambios importantes y úsala bajo tu propia responsabilidad.", "Cette application a été écrite avec l'aide importante d'un assistant de programmation IA (Claude), puis relue et testée par un humain. Elle modifie des runners, des unités systemd et des paramètres GitHub – vérifie les changements importants et utilise-la à tes propres risques.", "Este app foi escrito com muita ajuda de um assistente de programação com IA (Claude) e revisado e testado por uma pessoa. Ele altera runners, unidades do systemd e configurações do GitHub – confira as mudanças importantes e use por sua conta e risco."]),
    ("set.download_latest", ["Neueste Version herunterladen", "Download the latest version", "Descargar la versión más reciente", "Télécharger la dernière version", "Baixar a versão mais recente"]),
    ("set.general", ["Allgemein", "General", "General", "Général", "Geral"]),
    ("set.is_admin", ["Läuft als Administrator", "Running as administrator", "Ejecutándose como administrador", "Exécuté en tant qu'administrateur", "Rodando como administrador"]),
    ("set.is_admin_hint", ["Dienst-Änderungen brauchen keine weitere Abfrage.", "Service changes need no further prompt.", "Los cambios de servicio no necesitan más confirmaciones.", "Les modifications de service ne demandent plus de confirmation.", "Alterações de serviço não pedem mais confirmação."]),
    ("set.language", ["Sprache", "Language", "Idioma", "Langue", "Idioma"]),
    ("set.latest", ["Neueste Version auf GitHub", "Latest version on GitHub", "Versión más reciente en GitHub", "Dernière version sur GitHub", "Versão mais recente no GitHub"]),
    ("set.no_package", ["Kein lokales Paket – wird beim ersten neuen Runner heruntergeladen.", "No local package – downloaded with the first new runner.", "No hay paquete local: se descarga con el primer runner nuevo.", "Aucun paquet local – téléchargé avec le premier nouveau runner.", "Nenhum pacote local – baixado com o primeiro runner novo."]),
    ("set.normal_user", ["Normaler Benutzer", "Standard user", "Usuario estándar", "Utilisateur standard", "Usuário padrão"]),
    ("set.not_downloaded", ["nicht heruntergeladen", "not downloaded", "no descargada", "non téléchargée", "não baixada"]),
    ("set.package", ["Runner-Paket", "Runner package", "Paquete del runner", "Paquet du runner", "Pacote do runner"]),
    ("set.package_sub", ["Neue Runner werden aus dem neuesten lokalen Paket erstellt; danach aktualisieren sie sich selbst.", "New runners are created from the newest local package; after that they update themselves.", "Los runners nuevos se crean a partir del paquete local más reciente; después se actualizan solos.", "Les nouveaux runners sont créés à partir du paquet local le plus récent ; ensuite ils se mettent à jour eux-mêmes.", "Runners novos são criados a partir do pacote local mais recente; depois se atualizam sozinhos."]),
    ("set.pkg_delete_text_html", ["{file} wird gelöscht. Bestehende Runner sind nicht betroffen.", "{file} is deleted. Existing runners are not affected.", "Se elimina {file}. Los runners existentes no se ven afectados.", "{file} est supprimé. Les runners existants ne sont pas concernés.", "{file} é excluído. Runners existentes não são afetados."]),
    ("set.pkg_delete_title", ["Paket löschen?", "Delete package?", "¿Eliminar el paquete?", "Supprimer le paquet ?", "Excluir o pacote?"]),
    ("set.present", ["vorhanden", "present", "disponible", "présente", "disponível"]),
    ("set.refresh", ["Aktualisieren alle … Sekunden", "Refresh every … seconds", "Actualizar cada … segundos", "Actualiser toutes les … secondes", "Atualizar a cada … segundos"]),
    ("set.restart_admin", ["Als Administrator neu starten", "Restart as administrator", "Reiniciar como administrador", "Redémarrer en tant qu'administrateur", "Reiniciar como administrador"]),
    ("set.restart_admin_text", ["Die App wird geschlossen und mit Administrator-Rechten neu gestartet. Laufende Runner sind nicht betroffen.", "The app closes and starts again with administrator rights. Running runners are not affected.", "La aplicación se cierra y se vuelve a abrir con permisos de administrador. Los runners en ejecución no se ven afectados.", "L'application se ferme et redémarre avec les droits d'administrateur. Les runners en cours ne sont pas concernés.", "O app fecha e abre de novo com direitos de administrador. Runners em execução não são afetados."]),
    ("set.restart_admin_title", ["Als Administrator neu starten?", "Restart as administrator?", "¿Reiniciar como administrador?", "Redémarrer en tant qu'administrateur ?", "Reiniciar como administrador?"]),
    ("set.root", ["Runner-Ordner", "Runner folder", "Carpeta de runners", "Dossier des runners", "Pasta de runners"]),
    ("set.root_hint", ["Jeder Runner liegt in einem eigenen Unterordner (runner-1, runner-2, …).", "Each runner lives in its own sub-folder (runner-1, runner-2, …).", "Cada runner está en su propia subcarpeta (runner-1, runner-2, …).", "Chaque runner a son propre sous-dossier (runner-1, runner-2, …).", "Cada runner fica na própria subpasta (runner-1, runner-2, …)."]),
    ("set.watch", ["Weitere Repositories / Organisationen beobachten", "Watch more repositories / organizations", "Vigilar más repositorios / organizaciones", "Surveiller d'autres dépôts / organisations", "Acompanhar mais repositórios / organizações"]),
    ("set.watch_hint", ["Ihre Runner erscheinen unter „Nur auf GitHub“, auch ohne Ordner auf diesem PC, und sie stehen bei Variablen & Secrets zur Auswahl.", "Their runners appear under “Only on GitHub”, even without a folder on this PC, and they can be picked under Variables & secrets.", "Sus runners aparecen en «Solo en GitHub», aunque no tengan carpeta en este PC, y se pueden elegir en Variables y secretos.", "Leurs runners apparaissent sous « Uniquement sur GitHub », même sans dossier sur ce PC, et ils sont proposés dans Variables et secrets.", "Os runners deles aparecem em “Só no GitHub”, mesmo sem pasta neste PC, e podem ser escolhidos em Variáveis e segredos."]),
    ("set.watch_none", ["Keine – es werden die Repositories der lokalen Runner verwendet.", "None – the repositories of the local runners are used.", "Ninguno: se usan los repositorios de los runners locales.", "Aucun – les dépôts des runners locaux sont utilisés.", "Nenhum – são usados os repositórios dos runners locais."]),

    ("st.busy", ["Arbeitet an einem Job", "Working on a job", "Ejecutando un job", "Exécute un job", "Executando um job"]),
    ("st.busy_short", ["Beschäftigt", "Busy", "Ocupado", "Occupé", "Ocupado"]),
    ("st.connecting", ["Läuft · verbindet …", "Running · connecting …", "En ejecución · conectando …", "En cours · connexion …", "Rodando · conectando …"]),
    ("st.not_on_github", ["Auf GitHub nicht gefunden", "Not found on GitHub", "No encontrado en GitHub", "Introuvable sur GitHub", "Não encontrado no GitHub"]),
    ("st.offline", ["Offline", "Offline", "Desconectado", "Hors ligne", "Offline"]),
    ("st.online", ["Online", "Online", "En línea", "En ligne", "Online"]),
    ("st.online_ready", ["Online · bereit", "Online · ready", "En línea · listo", "En ligne · prêt", "Online · pronto"]),
    ("st.running", ["Läuft", "Running", "En ejecución", "En cours", "Rodando"]),
    ("st.stopped", ["Gestoppt", "Stopped", "Detenido", "Arrêté", "Parado"]),
    ("st.unregistered", ["Nicht registriert", "Not registered", "No registrado", "Non enregistré", "Não registrado"]),

    ("stop.busy_text", ["Der Runner arbeitet gerade an einem Job. Beim Stoppen wird dieser abgebrochen.", "The runner is working on a job right now. Stopping cancels it.", "El runner está ejecutando un job ahora mismo. Al detenerlo se cancela.", "Le runner exécute un job en ce moment. L'arrêter l'annule.", "O runner está executando um job agora. Parar o cancela."]),
    ("stop.busy_title", ["Job läuft", "Job running", "Job en curso", "Job en cours", "Job em andamento"]),

    ("svc.account", ["Dienstkonto", "Service account", "Cuenta del servicio", "Compte du service", "Conta do serviço"]),
    ("svc.delayed", ["Verzögerter Start", "Delayed start", "Inicio retrasado", "Démarrage différé", "Início atrasado"]),
    ("svc.hint", ["Ein Dienst unter „Netzwerkdienst“ oder „Lokales System“ sieht keine Tools aus deinem Benutzerprofil (z. B. rustup/cargo in %USERPROFILE%). Dafür das Benutzerkonto wählen. Für jede Dienst-Änderung fragt Windows nach Administrator-Rechten.", "A service as “Network service” or “Local system” does not see tools in your user profile (e.g. rustup/cargo in %USERPROFILE%). Choose the user account for that. Windows asks for administrator rights for every service change.", "Un servicio como «Servicio de red» o «Sistema local» no ve las herramientas de tu perfil (p. ej. rustup/cargo en %USERPROFILE%). Para eso elige la cuenta de usuario. Windows pide permisos de administrador en cada cambio del servicio.", "Un service en « Service réseau » ou « Système local » ne voit pas les outils de ton profil (p. ex. rustup/cargo dans %USERPROFILE%). Choisis alors le compte utilisateur. Windows demande les droits d'administrateur à chaque modification du service.", "Um serviço como “Serviço de rede” ou “Sistema local” não enxerga ferramentas do seu perfil (ex.: rustup/cargo em %USERPROFILE%). Para isso, escolha a conta de usuário. O Windows pede direitos de administrador a cada alteração do serviço."]),
    ("svc.network", ["Netzwerkdienst (Standard von GitHub)", "Network service (GitHub's default)", "Servicio de red (predeterminado de GitHub)", "Service réseau (par défaut chez GitHub)", "Serviço de rede (padrão do GitHub)"]),
    ("svc.no_password_text", ["Für einen Dienst unter einem Benutzerkonto braucht Windows dessen Passwort. Ohne Passwort startet der Dienst nur, wenn das Konto keines hat.", "For a service under a user account Windows needs its password. Without one the service only starts if the account has no password.", "Para un servicio con una cuenta de usuario, Windows necesita su contraseña. Sin ella, el servicio solo se inicia si la cuenta no tiene contraseña.", "Pour un service sous un compte utilisateur, Windows a besoin de son mot de passe. Sans lui, le service ne démarre que si le compte n'en a pas.", "Para um serviço com conta de usuário, o Windows precisa da senha dela. Sem senha, o serviço só inicia se a conta não tiver senha."]),
    ("svc.no_password_title", ["Kein Passwort", "No password", "Sin contraseña", "Pas de mot de passe", "Sem senha"]),
    ("svc.password", ["Passwort", "Password", "Contraseña", "Mot de passe", "Senha"]),
    ("svc.system", ["Lokales System", "Local system", "Sistema local", "Système local", "Sistema local"]),
    ("svc.user", ["Benutzerkonto …", "User account …", "Cuenta de usuario …", "Compte utilisateur …", "Conta de usuário …"]),
    ("svc.test_logon", ["Anmeldung testen", "Test sign-in", "Probar inicio de sesión", "Tester la connexion", "Testar login"]),
    ("svc.testing", ["Prüfe …", "Checking …", "Comprobando …", "Vérification …", "Verificando …"]),
    ("svc.username", ["Benutzer", "User", "Usuario", "Utilisateur", "Usuário"]),

    ("tab.edit", ["Bearbeiten", "Edit", "Editar", "Modifier", "Editar"]),
    ("tab.env", ["Umgebung (.env)", "Environment (.env)", "Entorno (.env)", "Environnement (.env)", "Ambiente (.env)"]),
    ("tab.logs", ["Logs", "Logs", "Logs", "Journaux", "Logs"]),
    ("tab.overview", ["Übersicht", "Overview", "Resumen", "Aperçu", "Visão geral"]),

    ("toast.env_saved", [".env gespeichert.", ".env saved.", ".env guardado.", ".env enregistré.", ".env salvo."]),
    ("toast.labels_saved", ["Labels gespeichert.", "Labels saved.", "Etiquetas guardadas.", "Étiquettes enregistrées.", "Rótulos salvos."]),
    ("toast.moved", ["In die Gruppe verschoben.", "Moved to the group.", "Movido al grupo.", "Déplacé dans le groupe.", "Movido para o grupo."]),
    ("toast.refreshing", ["Aktualisiere …", "Refreshing …", "Actualizando …", "Actualisation …", "Atualizando …"]),
    ("toast.removed", ["Von GitHub entfernt.", "Removed from GitHub.", "Quitado de GitHub.", "Retiré de GitHub.", "Removido do GitHub."]),
    ("toast.secret_deleted", ["Secret gelöscht.", "Secret deleted.", "Secreto eliminado.", "Secret supprimé.", "Segredo excluído."]),
    ("toast.secret_saved", ["Secret gespeichert.", "Secret saved.", "Secreto guardado.", "Secret enregistré.", "Segredo salvo."]),
    ("toast.settings_saved", ["Einstellungen gespeichert.", "Settings saved.", "Ajustes guardados.", "Paramètres enregistrés.", "Configurações salvas."]),
    ("toast.var_deleted", ["Variable gelöscht.", "Variable deleted.", "Variable eliminada.", "Variable supprimée.", "Variável excluída."]),
    ("toast.var_saved", ["Variable gespeichert.", "Variable saved.", "Variable guardada.", "Variable enregistrée.", "Variável salva."]),

    ("vars.choose", ["Wähle ein Repository oder eine Organisation.", "Choose a repository or an organization.", "Elige un repositorio o una organización.", "Choisis un dépôt ou une organisation.", "Escolha um repositório ou uma organização."]),
    ("vars.del_secret_text_html", ["{name} wird in {scope} gelöscht. Workflows, die es brauchen, schlagen danach fehl.", "{name} is deleted in {scope}. Workflows that need it fail afterwards.", "Se elimina {name} en {scope}. Los workflows que lo necesiten fallarán.", "{name} est supprimé dans {scope}. Les workflows qui en ont besoin échoueront.", "{name} é excluído em {scope}. Workflows que precisam dele vão falhar."]),
    ("vars.del_secret_title", ["Secret löschen?", "Delete secret?", "¿Eliminar el secreto?", "Supprimer le secret ?", "Excluir o segredo?"]),
    ("vars.del_var_text_html", ["{name} wird in {scope} gelöscht.", "{name} is deleted in {scope}.", "Se elimina {name} en {scope}.", "{name} est supprimée dans {scope}.", "{name} é excluída em {scope}."]),
    ("vars.del_var_title", ["Variable löschen?", "Delete variable?", "¿Eliminar la variable?", "Supprimer la variable ?", "Excluir a variável?"]),
    ("vars.edit_title", ["Variable {name}", "Variable {name}", "Variable {name}", "Variable {name}", "Variável {name}"]),
    ("vars.name_hint_html", ["Buchstaben, Ziffern, _ – in Workflows: ${{ vars.NAME }}", "Letters, digits, _ – in workflows: ${{ vars.NAME }}", "Letras, dígitos, _; en workflows: ${{ vars.NAME }}", "Lettres, chiffres, _ – dans les workflows : ${{ vars.NAME }}", "Letras, dígitos, _ – nos workflows: ${{ vars.NAME }}"]),
    ("vars.new_secret", ["Neues Secret", "New secret", "Nuevo secreto", "Nouveau secret", "Novo segredo"]),
    ("vars.new_variable", ["Neue Variable", "New variable", "Nueva variable", "Nouvelle variable", "Nova variável"]),
    ("vars.no_secrets", ["Keine Secrets.", "No secrets.", "No hay secretos.", "Aucun secret.", "Nenhum segredo."]),
    ("vars.no_variables", ["Keine Variablen.", "No variables.", "No hay variables.", "Aucune variable.", "Nenhuma variável."]),
    ("vars.other", ["Anderes …", "Other …", "Otro …", "Autre …", "Outro …"]),
    ("vars.other_label", ["Anderes Repository / andere Organisation", "Other repository / organization", "Otro repositorio / organización", "Autre dépôt / organisation", "Outro repositório / organização"]),
    ("vars.secret_again_title", ["Secret {name} neu setzen", "Set secret {name} again", "Volver a establecer el secreto {name}", "Redéfinir le secret {name}", "Definir o segredo {name} de novo"]),
    ("vars.secret_ph", ["Wird verschlüsselt an GitHub geschickt und ist danach nicht mehr lesbar.", "Sent to GitHub encrypted and can't be read afterwards.", "Se envía cifrado a GitHub y después ya no se puede leer.", "Envoyé chiffré à GitHub, il ne peut plus être lu ensuite.", "É enviado criptografado ao GitHub e depois não pode mais ser lido."]),
    ("vars.secrets", ["Secrets", "Secrets", "Secretos", "Secrets", "Segredos"]),
    ("vars.secrets_sub", ["Verschlüsselt; Werte können nur gesetzt, nie gelesen werden.", "Encrypted; values can only be set, never read.", "Cifrados; los valores solo se pueden establecer, nunca leer.", "Chiffrés ; les valeurs peuvent seulement être définies, jamais lues.", "Criptografados; os valores só podem ser definidos, nunca lidos."]),
    ("vars.set_again", ["Neu setzen", "Set again", "Volver a establecer", "Redéfinir", "Definir de novo"]),
    ("vars.sub_html", ["GitHub Actions: vars.NAME und secrets.NAME in Workflows", "GitHub Actions: vars.NAME and secrets.NAME in workflows", "GitHub Actions: vars.NAME y secrets.NAME en los workflows", "GitHub Actions : vars.NAME et secrets.NAME dans les workflows", "GitHub Actions: vars.NAME e secrets.NAME nos workflows"]),
    ("vars.variables", ["Variablen", "Variables", "Variables", "Variables", "Variáveis"]),
    ("vars.variables_sub", ["Nicht geheim, im Klartext lesbar.", "Not secret, readable in plain text.", "No son secretas; legibles en texto plano.", "Non secrètes, lisibles en clair.", "Não são secretas; legíveis em texto puro."]),

    ("vis.all", ["Alle Repositories", "All repositories", "Todos los repositorios", "Tous les dépôts", "Todos os repositórios"]),
    ("vis.private", ["Private Repositories", "Private repositories", "Repositorios privados", "Dépôts privés", "Repositórios privados"]),
    ("vis.selected", ["Ausgewählte Repositories", "Selected repositories", "Repositorios seleccionados", "Dépôts sélectionnés", "Repositórios selecionados"]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::tests::placeholders;

    #[test]
    fn rows_complete() {
        let mut seen = std::collections::HashSet::new();
        assert!(TEXTS.len() > 200);
        for (k, v) in TEXTS {
            assert!(seen.insert(*k), "duplicate key {k}");
            let p = placeholders(v[0]);
            for (i, s) in v.iter().enumerate() {
                assert!(!s.trim().is_empty(), "{k} empty in {}", LANGS[i].0);
                assert_eq!(placeholders(s), p, "{k}: placeholders differ in {}", LANGS[i].0);
            }
        }
    }

    #[test]
    fn same_languages_as_the_backend() {
        assert_eq!(LANGS.map(|(c, _)| c), i18n::LANGS);
        assert_eq!(pick_lang("pt-PT"), "pt-BR");
        assert_eq!(pick_lang("de_CH.UTF-8"), "de");
        assert_eq!(pick_lang("ja"), "en");
    }

    /// Every `t("key")` and `tf("key")` in the UI code has a row.
    #[test]
    fn used_keys_exist() {
        let src = format!("{}/src", env!("CARGO_MANIFEST_DIR"));
        let mut files: Vec<_> = ["main.rs", "widgets.rs", "ops.rs"].iter().map(|f| format!("{src}/{f}").into()).collect();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        walk(std::path::Path::new(&format!("{src}/pages")), &mut files);
        for f in files {
            let s = std::fs::read_to_string(&f).unwrap();
            for call in ["t(\"", "tf(\""] {
                for (i, _) in s.match_indices(call) {
                    if s[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
                        continue;
                    }
                    let rest = &s[i + call.len()..];
                    let key = &rest[..rest.find('"').unwrap()];
                    assert!(TEXTS.iter().any(|(k, _)| *k == key), "{}: unknown text key {key}", f.display());
                }
            }
        }
    }
}
