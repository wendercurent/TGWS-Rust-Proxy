package com.amurcanov.tgwsproxy.ui

import androidx.annotation.RequiresApi
import android.app.Activity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.LocalSaveableStateRegistry
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.*
import androidx.compose.ui.unit.dp
import dev.wendercurent.tgws.turndiag.PersonalProfiles
import kotlinx.coroutines.*

private const val RSTREAM_ACCOUNT = "https://rstream.io/auth"
private const val RSTREAM_DASHBOARD = "https://rstream.io/dashboard"
private val buttonShape = RoundedCornerShape(18.dp)

@Composable
internal fun Title(text: String) {
    Text(text, Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.SemiBold)
}

@Composable
internal fun Body(text: String) {
    Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
}

@Composable
internal fun MainAction(text: String, onClick: () -> Unit, enabled: Boolean = true) {
    Button(onClick, Modifier.fillMaxWidth().heightIn(min = 50.dp), enabled = enabled, shape = buttonShape) { Text(text) }
}

@Composable
internal fun SubAction(text: String, onClick: () -> Unit, enabled: Boolean = true) {
    OutlinedButton(onClick, Modifier.fillMaxWidth().heightIn(min = 48.dp), enabled = enabled, shape = buttonShape) { Text(text) }
}

@Composable
internal fun CallOption(icon: ImageVector, title: String, detail: String, onClick: () -> Unit) {
    Surface(onClick = onClick, color = MaterialTheme.colorScheme.surface, shape = buttonShape, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(14.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Icon(icon, null, tint = MaterialTheme.colorScheme.secondary)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(title, style = MaterialTheme.typography.titleSmall)
                Body(detail)
            }
            Icon(Icons.Default.ChevronRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}


@Composable
internal fun SetupChoices(choose: (String) -> Unit, trial: () -> Unit) {
    Title("Добавить профиль")
    Body("Выберите сервис для звонков. В обоих случаях понадобится личный аккаунт.")
    ProviderChoice("rstream", "Free · 5 ГБ в месяц",
        "Endpoint или ID проекта и личный ключ (PAT).",
        "TGWS сам запрашивает доступ при включении, если это нужно.") { choose("rstream") }
    ProviderChoice("ExpressTURN", "Free · 1000 ГБ в месяц",
        "Адрес сервера, имя пользователя и пароль TURN из кабинета.",
        "Если данные изменятся, обновите их вручную.") { choose("expressturn") }
    Text("Импорт данных", style = MaterialTheme.typography.titleMedium, modifier = Modifier.semantics { heading() })
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        CallOption(Icons.Default.Cloud, "Cloudflare", "Импорт доступа, выданного вашим проектом Realtime.") { choose("cloudflare") }
        CallOption(Icons.Default.Public, "Xirsys", "Импорт динамического доступа выбранного канала.") { choose("xirsys") }
        CallOption(Icons.Default.FolderOpen, "У меня уже есть данные подключения", "Открыть файл или вставить данные от своего сервиса.") { choose("generic") }
    }
    HorizontalDivider()
    CallOption(Icons.Default.Timer, "Сначала попробовать", "Одна проверка TGWS · 1 мин 45 с или 3 МиБ.", trial)
}

@Composable
private fun ProviderChoice(name: String, plan: String, fields: String, renewal: String, select: () -> Unit) {
    AppSectionCard(contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(name, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
        Text(plan, color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
        Text(fields, style = MaterialTheme.typography.bodyMedium)
        Body(renewal)
        FilledTonalButton(onClick = select, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp), shape = buttonShape) {
            Text("Подключить $name")
        }
    }
}

@Composable
internal fun GuideAction(onGuide: () -> Unit) {
    TextButton(onClick = onGuide) {
        Icon(Icons.AutoMirrored.Filled.HelpOutline, null, Modifier.size(18.dp))
        Spacer(Modifier.width(6.dp))
        Text("Где найти?")
    }
}

@Composable
internal fun RstreamStep(step: Int, guide: () -> Unit, browser: (String) -> Unit, next: () -> Unit) {
    val title = listOf("Откройте личный проект", "Найдите идентификатор проекта", "Создайте ключ подключения")[step-1]
    Text("rstream · Шаг $step из 4", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
    Title(title)
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        when (step) {
            1 -> {
                Body("Войдите на rstream. В разделе Workspace projects откройте свой проект или нажмите Create new project и выберите бесплатный тариф (Basic на сайте). Включено 5 ГБ TURN в месяц.")
                SubAction("Открыть rstream", { browser(RSTREAM_ACCOUNT) })
            }
            2 -> {
                Body("В проекте откройте Overview → Project overview → Details. Скопируйте Endpoint и вставьте в поле «Project endpoint» в TGWS на шаге 4. Можно использовать Project ID из расположенной ниже области Project identifier и выбрать в TGWS «ID проекта».")
                SubAction("Перейти в кабинет", { browser(RSTREAM_DASHBOARD) })
            }
            else -> {
                Body("Откройте Personal tokens → Create new token → Access token (PAT). Для Control plane API permissions и Engine API permissions выберите No permissions.")
                Body("В TURN permissions выберите Select permissions → TURN Credentials: Create (turn.credentials.create). Для TURN Relay оставьте No-Access.")
                Body("В Project access выберите Selected projects и свой проект. Нажмите Create token и скопируйте ключ для поля «Ключ подключения (PAT)».")
                SubAction("Открыть Personal tokens", { browser("https://rstream.io/dashboard/account/tokens") })
            }
        }
        GuideAction(guide)
    }
    MainAction(if (step == 3) "Ввести данные" else "Далее", next)
}

@Composable
private fun NameField(draft: CallInputDraft.Inputs, busy: Boolean, next: FocusRequester? = null) {
    TgwsField(
        draft.name, { if (it.length <= 80) draft.name = it }, "Название профиля",
        enabled = !busy, isError = draft.name.isBlank(),
        hint = if (draft.name.isBlank()) "Введите название профиля." else null,
        keyboardOptions = KeyboardOptions(imeAction = if (next != null) ImeAction.Next else ImeAction.Done),
        keyboardActions = KeyboardActions(onNext = { next?.requestFocus() })
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
@RequiresApi(26)
internal fun ProfileInputs(activity: Activity, provider: String, existing: PersonalProfiles.Info?, busy: Boolean, guide: () -> Unit,
                         submit: (String, String, String, String, Boolean) -> Unit) {
    val express = provider == "expressturn"
    val drafts = rememberCallInputDraft(activity)
    val draft = remember(provider, existing?.id) {
        drafts.open(
            "fields/$provider/${existing?.id.orEmpty()}",
            existing?.name ?: "Мой " + providerName(provider),
            if (express && existing != null) {
                existing.host + if (existing.udpPort > 0) ":${existing.udpPort}" else ""
            } else existing?.project.orEmpty(),
            existing?.byId == true
        )
    }
    val serverFocus = remember { FocusRequester() }
    val usernameFocus = remember { FocusRequester() }
    val secretFocus = remember { FocusRequester() }
    ProtectInputWindow(draft.username.isNotEmpty())
    if (!express && existing == null) Text("rstream · Шаг 4 из 4", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
    Title(if (existing != null) "Настройки подключения" else if (express) "Подключить ExpressTURN" else "Подключите свой проект")
    if (express) {
        Body("В Dashboard скопируйте TURN Servers вместе с портом, затем Username и Password. Для тарифа Free используйте UDP на порту 3478.")
        SubAction("Открыть ExpressTURN", { openOfficialPage(activity, "https://www.expressturn.com/") }, !busy)
    }
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(14.dp)) {
        if (existing == null) NameField(draft, busy, serverFocus)
        if (!express) FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            FilterChip(!draft.byId, { draft.byId = false }, { Text("Endpoint") }, enabled = !busy)
            FilterChip(draft.byId, { draft.byId = true }, { Text("ID проекта") }, enabled = !busy)
        }
        TgwsField(
            draft.server, { if (it.length <= 512) draft.server = it },
            if (express) "Адрес сервера" else if (draft.byId) "Project ID" else "Project endpoint",
            modifier = Modifier.focusRequester(serverFocus), enabled = !busy,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Next),
            keyboardActions = KeyboardActions(onNext = {
                if (express) usernameFocus.requestFocus() else secretFocus.requestFocus()
            })
        )
        if (express) CompositionLocalProvider(LocalSaveableStateRegistry provides null) {
            TgwsField(
                draft.username, { if (it.length <= 1024) draft.username = it }, "Имя пользователя",
                modifier = Modifier.focusRequester(usernameFocus), enabled = !busy,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii, imeAction = ImeAction.Next),
                keyboardActions = KeyboardActions(onNext = { secretFocus.requestFocus() })
            )
        }
        TgwsField(
            draft.secret, { if (it.length <= 8192) draft.secret = it },
            if (express) "Пароль" else "Ключ подключения (PAT)",
            modifier = Modifier.focusRequester(secretFocus), enabled = !busy, secret = true,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            hint = if (express) "Используйте пароль TURN из кабинета ExpressTURN."
                else "TGWS проверит право на выдачу TURN-доступа и зашифрует ключ на этом телефоне."
        )
        GuideAction(guide)
    }
    MainAction(
        if (express) "Сохранить данные" else "Проверить и сохранить",
        { submit(draft.name.trim(), draft.server.trim(), draft.username, draft.secret, draft.byId) },
        !busy && draft.name.isNotBlank() && draft.server.isNotBlank() &&
            draft.secret.isNotBlank() && (!express || draft.username.isNotBlank())
    )
}

@Composable
internal fun TrialExplanation(open: () -> Unit, next: () -> Unit) {
    Title("Короткая проверка")
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("1 мин 45 с или 3 МиБ", color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.titleLarge)
        Body("TGWS остановит маршрут, когда будет достигнут первый из этих пределов.")
        Body("Откройте публичный генератор rstream, получите пробные TURN-данные и скопируйте их или сохраните файл. Доступ генератора действует час с момента выдачи.")
        SubAction("Открыть генератор rstream", open)
    }
    Body("Данные нужны только для этой проверки. После остановки TGWS освободит маршрут.")
    MainAction("Ввести пробные данные", next)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
@RequiresApi(26)
internal fun ImportStep(activity: Activity, busy: Boolean, provider: String, existing: PersonalProfiles.Info?, trial: Boolean,
                       guide: () -> Unit, report: (String) -> Unit, save: (String, ByteArray) -> Unit) {
    val drafts = rememberCallInputDraft(activity)
    val draft = remember(provider, existing?.id, trial) {
        drafts.open("import/$trial/$provider/${existing?.id.orEmpty()}", existing?.name ?: "Мой " + providerName(provider))
    }
    Title(when { trial -> "Запустить проверку"; existing != null -> "Обновить данные доступа"
        provider == "generic" -> "Импорт подключения"; else -> "Подключить " + providerName(provider) })
    Body(when {
        trial -> "Выберите файл генератора rstream или вставьте его ответ. Проверка ограничена 1 мин 45 с и 3 МиБ."
        provider == "cloudflare" -> "Нужен ответ вашего сервера с временными iceServers. Постоянный ключ выдачи остаётся на вашем сервере. Обновление в TGWS выполняется вручную."
        provider == "xirsys" -> "Используйте динамический ответ для своего канала (v.iceServers). После первых 30 дней Free включает 500 МБ в месяц, один регион и два канала. Импорт обновляется вручную."
        else -> "Откройте выданный вашим сервисом файл или вставьте ответ с urls или iceServers. Когда срок доступа закончится, импортируйте новые данные."
    })
    if (!trial && provider == "cloudflare") Body("Общие для SFU и TURN 1000 ГБ в месяц включены в бесплатный объём. Сверх него возможна оплата. При активации Cloudflare может запросить платёжный способ.")
    if (!trial) GuideAction(guide)
    if (!trial && existing == null) NameField(draft, busy)
    var loading by remember { mutableStateOf(false) }
    ProtectInputWindow(draft.text.isNotEmpty() || draft.file != null)
    val scope = rememberCoroutineScope()
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            loading = true
            scope.launch {
                try {
                    val bytes = readDocument(activity, uri)
                    draft.replaceFile(bytes)
                } catch (_: TimeoutCancellationException) { report("Документ не ответил вовремя. Выберите локальную копию файла.") }
                catch (cancel: CancellationException) { throw cancel }
                catch (_: Exception) { report("Не удалось прочитать файл. Выберите JSON размером до 32 КиБ.") }
                finally { loading = false }
            }
        }
    }
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(!draft.paste, { draft.paste = false }, { Text("Из файла") }, enabled = !busy && !loading)
            FilterChip(draft.paste, { draft.paste = true }, { Text("Вставить текст") }, enabled = !busy && !loading)
        }
        if (draft.paste) {
            TgwsField(
                draft.text, { if (it.length <= 32768) draft.text = it }, "Данные подключения",
                hint = "Вставьте JSON целиком.", enabled = !busy, secret = true,
                singleLine = false, minLines = 3, maxLines = 6,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done)
            )
        } else SubAction(if (loading) "Чтение…" else if (draft.file == null) "Выбрать файл" else "Файл выбран · Изменить", {
            try { picker.launch(arrayOf("*/*")) } catch (_: android.content.ActivityNotFoundException) { report("Системный выбор файла недоступен. Вставьте текст.") }
        }, !loading && !busy)
    }
    MainAction(when { trial -> "Начать короткую проверку"; existing != null -> "Обновить данные"; else -> "Сохранить профиль" }, {
        val raw = if (draft.paste) draft.text.toByteArray(Charsets.UTF_8) else draft.file?.copyOf()
        if (raw != null) save(draft.name.trim(), raw)
    }, !busy && !loading && (trial || draft.name.isNotBlank()) && if (draft.paste) draft.text.isNotBlank() else draft.file != null)
}
