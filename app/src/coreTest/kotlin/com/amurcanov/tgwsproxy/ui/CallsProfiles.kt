package com.amurcanov.tgwsproxy.ui

import androidx.annotation.RequiresApi
import android.text.format.Formatter
import androidx.compose.foundation.clickable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.wendercurent.tgws.turndiag.PersonalProfiles
import kotlinx.coroutines.delay
import java.util.Date

@RequiresApi(26)
private fun updateLabel(info: PersonalProfiles.Info) = if (info.kind == "rstream") "Автообновление при включении" else "Обновление вручную"

internal enum class ProfileAction { Open, Enable, Select, Switch, Rename, Edit, Remove, Stop, OpenTelegram }

@Composable
internal fun CompactProfileName(text: String, isHeading: Boolean = false) {
    var expanded by remember(text) { mutableStateOf(false) }
    var clipped by remember(text) { mutableStateOf(false) }
    val toggle = if (expanded) "Свернуть название" else "Показать полное название"
    val target = if (clipped || expanded) {
        Modifier.heightIn(min = 48.dp).clickable(onClickLabel = toggle) { expanded = !expanded }
    } else Modifier
    Row(Modifier.fillMaxWidth().then(target), verticalAlignment = Alignment.CenterVertically) {
        Text(
            text, modifier = Modifier.weight(1f).then(if (isHeading) Modifier.semantics { heading() } else Modifier),
            maxLines = if (expanded) Int.MAX_VALUE else 1,
            overflow = TextOverflow.Ellipsis,
            style = if (isHeading) MaterialTheme.typography.titleLarge else MaterialTheme.typography.bodyMedium,
            color = if (isHeading) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
            onTextLayout = { if (!expanded) clipped = it.hasVisualOverflow }
        )
        if (clipped || expanded) {
            Icon(if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore, null,
                tint = MaterialTheme.colorScheme.primary)
        }
    }
}

// Expiry constrains a new connection only. A managed rstream project can refresh on start.
@RequiresApi(26)
internal fun needsProfileUpdate(info: PersonalProfiles.Info, now: Long = System.currentTimeMillis() / 1000): Boolean =
    !info.hasUdp || (info.kind != "rstream" && info.expiresAt > 0 && now >= info.expiresAt)

@RequiresApi(26)
internal fun updatePrompt(info: PersonalProfiles.Info): String =
    if (!info.hasUdp) "Для звонков нужны данные TURN/UDP."
    else "Срок доступа для нового подключения истёк. Обновите данные профиля."

@Composable
@RequiresApi(26)
internal fun requiresUpdate(info: PersonalProfiles.Info): Boolean {
    var required by remember(info) { mutableStateOf(needsProfileUpdate(info)) }
    if (!required && info.kind != "rstream" && info.expiresAt > 0) {
        LaunchedEffect(info) {
            delay((info.expiresAt * 1000 - System.currentTimeMillis()).coerceAtLeast(0))
            required = needsProfileUpdate(info)
        }
    }
    return required
}

// Selecting controls the next start. Only an explicit switch can interrupt an active call.
@RequiresApi(26)
internal fun primaryProfileAction(info: PersonalProfiles.Info, route: RouteUi): ProfileAction? = when {
    needsProfileUpdate(info) -> ProfileAction.Edit
    !info.selected -> ProfileAction.Select
    !route.busy -> ProfileAction.Enable
    else -> null
}

@RequiresApi(26)
internal fun switchAction(info: PersonalProfiles.Info, route: RouteUi, ticket: Long,
                          now: Long = System.currentTimeMillis() / 1000): ProfileAction? = when {
    !route.busy || route.state == "stopping" || route.session != ticket || ticket <= 0 || route.owner == info.id -> null
    needsProfileUpdate(info, now) -> ProfileAction.Edit
    else -> ProfileAction.Switch
}

@Composable
@RequiresApi(26)
internal fun ProfileList(
    profiles: List<PersonalProfiles.Info>, route: RouteUi, busy: Boolean,
    enable: () -> Unit, stop: () -> Unit, telegram: () -> Unit, add: () -> Unit,
    action: (ProfileAction, PersonalProfiles.Info) -> Unit
) {
    val selected = profiles.firstOrNull { it.selected }
    val running = profiles.firstOrNull { route.busy && it.id == route.owner }
    if (!route.busy && route.trial && route.reason.isNotBlank()) {
        AppSectionCard(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("Последняя короткая проверка", style = MaterialTheme.typography.titleSmall)
            Body(routeMessage(route.reason))
        }
    }
    if (selected == null && !route.busy) {
        AppSectionCard(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Title("Настройте звонки")
            Body("Добавьте свой первый профиль, чтобы включить маршрут для голосовых и видеозвонков в Telegram.")
            MainAction("Добавить профиль", add, !busy)
        }
    } else {
        AppSectionCard(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            val label = when {
                route.busy && route.trial -> "Короткая проверка"
                route.busy -> running?.name ?: "Маршрут Telegram"
                else -> selected?.name.orEmpty()
            }
            Text(if (route.busy) "Сейчас используется" else "Выбран для подключения",
                style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
            CompactProfileName(label, isHeading = true)
            Body(if (!route.busy && route.owner != selected?.id) "Звонки выключены" else route.title)
            if (route.busy && selected != null && selected.id != route.owner)
                CompactProfileName("Далее · " + selected.name)
            if (route.state == "error" && !route.busy && route.owner == selected?.id) Body(routeMessage(route.reason))
            when {
                route.state == "stopping" -> LinearProgressIndicator(Modifier.fillMaxWidth())
                route.routed -> {
                    MainAction("Выключить звонки", stop, !busy)
                    TextButton(onClick = telegram) { Text("Открыть Telegram") }
                }
                route.busy -> SubAction("Отменить подключение", stop, !busy)
                selected != null && requiresUpdate(selected) -> {
                    Body(updatePrompt(selected))
                    MainAction("Обновить данные доступа", { action(ProfileAction.Edit, selected) }, !busy)
                }
                else -> MainAction("Включить звонки", enable, !busy && selected != null)
            }
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("Мои профили", Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleMedium)
            TextButton(onClick = add, enabled = !busy) {
                Icon(Icons.Default.Add, null, Modifier.size(20.dp)); Spacer(Modifier.width(4.dp)); Text("Добавить")
            }
        }
    }
    profiles.forEach { info -> key(info.id) {
        var menu by remember { mutableStateOf(false) }
        val update = requiresUpdate(info)
        AppSectionCard(contentPadding = PaddingValues(start = 16.dp, end = 6.dp, top = 8.dp, bottom = 8.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f).heightIn(min = 52.dp).clickable(enabled = !busy, onClickLabel = "Настройки подключения") { action(ProfileAction.Open, info) }.padding(vertical = 5.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Text(info.name, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Body(providerName(info.provider) + " · " + updateLabel(info))
                    if (info.selected || info.id == running?.id) Text(when {
                        info.selected && info.id == running?.id -> "Выбран · Сейчас используется"
                        info.id == running?.id -> "Сейчас используется"
                        else -> "Выбран для следующего подключения"
                    }, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
                }
                Box {
                    IconButton(onClick = { menu = true }, enabled = !busy) { Icon(Icons.Default.MoreVert, "Действия профиля «" + info.name + "»") }
                    DropdownMenu(
                        expanded = menu,
                        onDismissRequest = { menu = false },
                        modifier = Modifier.widthIn(max = 300.dp),
                        shape = RoundedCornerShape(24.dp),
                        containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
                        shadowElevation = 6.dp,
                    ) {
                        fun choose(choice: ProfileAction) { menu = false; action(choice, info) }
                        if (!info.selected && !update)
                            ProfileMenuAction(if (route.busy) "Выбрать на будущее" else "Выбрать профиль", Icons.Default.Check) {
                                choose(ProfileAction.Select)
                            }
                        if (route.busy && running?.id != info.id && !update && route.state != "stopping")
                            ProfileMenuAction("Переключиться сейчас", Icons.Default.SwapHoriz) { choose(ProfileAction.Switch) }
                        ProfileMenuAction("Настройки подключения", Icons.Default.Tune) { choose(ProfileAction.Open) }
                        ProfileMenuAction("Переименовать", Icons.Default.Edit) { choose(ProfileAction.Rename) }
                        if (info.kind != "rstream") ProfileMenuAction("Обновить данные доступа", Icons.Default.Refresh) {
                            choose(ProfileAction.Edit)
                        }
                        HorizontalDivider(Modifier.padding(horizontal = 18.dp, vertical = 5.dp))
                        ProfileMenuAction("Удалить профиль", Icons.Default.DeleteOutline, destructive = true) {
                            choose(ProfileAction.Remove)
                        }
                    }
                }
            }
        }
    } }
    if (profiles.isEmpty() && !route.busy)
        Body("Сохранённые подключения появятся здесь. Основной прокси настраивается отдельно.")
}

@Composable
private fun ProfileMenuAction(label: String, icon: ImageVector, destructive: Boolean = false, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val tint = if (destructive) colors.error else colors.onSurface
    DropdownMenuItem(
        text = { Text(label, color = tint) },
        onClick = onClick,
        modifier = Modifier.padding(horizontal = 8.dp).clip(RoundedCornerShape(16.dp)),
        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
        leadingIcon = { Icon(icon, null, tint = if (destructive) tint else colors.primary) }
    )
}

@Composable
@RequiresApi(26)
internal fun ProfileDetails(info: PersonalProfiles.Info, route: RouteUi, busy: Boolean,
                           check: () -> Unit, refresh: () -> Unit, guide: () -> Unit,
                           cabinet: () -> Unit, action: (ProfileAction) -> Unit) {
    val context = LocalContext.current
    val active = route.busy && route.owner == info.id
    val update = requiresUpdate(info)
    Title(info.name)
    Text(when {
        active && info.selected -> "Сейчас используется · Выбран"
        active -> "Сейчас используется"
        info.selected && route.busy -> "Выбран для следующего подключения"
        info.selected -> "Выбран для подключения"
        else -> "Сохранённый профиль"
    }, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
    if (active) {
        Body(route.title)
        MainAction(if (route.routed) "Выключить звонки" else "Отменить подключение",
            { action(ProfileAction.Stop) }, !busy && route.state != "stopping")
        if (route.routed && route.state != "stopping") {
            TextButton(onClick = { action(ProfileAction.OpenTelegram) }) { Text("Открыть Telegram") }
        }
        if (!info.selected && !update) {
            SubAction("Выбрать на будущее", { action(ProfileAction.Select) }, !busy)
        }
    } else {
        if (update) Body(updatePrompt(info))
        else if (route.busy) Body("Текущий маршрут продолжает работать. Переключение сейчас может прервать звонок.")
        when (primaryProfileAction(info, route)) {
            ProfileAction.Enable -> MainAction("Включить звонки", { action(ProfileAction.Enable) }, !busy)
            ProfileAction.Select -> MainAction(if (route.busy) "Выбрать на будущее" else "Использовать этот профиль",
                { action(ProfileAction.Select) }, !busy)
            ProfileAction.Edit -> MainAction("Обновить данные доступа", refresh, !busy)
            else -> Unit
        }
        if (route.busy && !update && route.state != "stopping") {
            SubAction("Переключиться сейчас", { action(ProfileAction.Switch) }, !busy)
        }
    }
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(providerName(info.provider) + " · " + accessLabel(info), style = MaterialTheme.typography.titleMedium)
        if (info.host.isNotBlank()) Body("Сервер · " + info.host)
        if (info.expiresAt > 0) {
            val deadline = Date(info.expiresAt * 1000)
            val date = android.text.format.DateFormat.getMediumDateFormat(context).format(deadline)
            val time = android.text.format.DateFormat.getTimeFormat(context).format(deadline)
            Body("Доступ для нового подключения до $date · $time")
        } else Body("Срок доступа неизвестен. Уточните его у провайдера.")
        HorizontalDivider()
        Text(updateLabel(info), style = MaterialTheme.typography.titleSmall)
        Body(when (info.kind) {
            "rstream" -> "При необходимости TGWS запросит новый доступ по вашему ключу. Если вы заменили ключ, укажите новый в этом профиле."
            "static" -> "Если данные изменились, скопируйте адрес, имя пользователя и пароль из Dashboard в этот профиль."
            else -> "Получите у провайдера свежий файл или JSON и обновите этот профиль. Название сохранится."
        })
        if (active) Body("Для обновления данных сначала выключите этот маршрут.")
        if (route.owner == info.id && route.tx + route.rx > 0) Body("Передано через TGWS · " + Formatter.formatShortFileSize(context, route.tx + route.rx))
        if (route.owner == info.id && route.state == "error" && !route.busy) Body(routeMessage(route.reason))
        if (!update) TextButton(onClick = refresh, enabled = !busy && !active) {
            Text(if (info.kind == "rstream") "Получить новый доступ" else "Обновить данные доступа")
        }
        if (!route.busy && !update) SubAction("Проверить сервер", check, !busy)
    }
    AppSectionCard(contentPadding = PaddingValues(8.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        TextButton(onClick = guide) {
            Icon(Icons.AutoMirrored.Filled.HelpOutline, null)
            Spacer(Modifier.width(8.dp))
            Text("Инструкция · " + providerName(info.provider))
        }
        if (info.provider != "generic") {
            TextButton(onClick = cabinet) {
                Icon(Icons.AutoMirrored.Filled.OpenInNew, null)
                Spacer(Modifier.width(8.dp))
                Text("Кабинет провайдера")
            }
        }
        HorizontalDivider()
        if (info.kind == "rstream") {
            TextButton(onClick = { action(ProfileAction.Edit) }, enabled = !busy && !active) {
                Icon(Icons.Default.Key, null)
                Spacer(Modifier.width(8.dp))
                Text("Изменить проект или ключ")
            }
        }
        TextButton(onClick = { action(ProfileAction.Rename) }, enabled = !busy) {
            Icon(Icons.Default.Edit, null)
            Spacer(Modifier.width(8.dp))
            Text("Переименовать")
        }
    }
    TextButton(onClick = { action(ProfileAction.Remove) }, enabled = !busy,
        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
        Icon(Icons.Default.DeleteOutline, null); Spacer(Modifier.width(6.dp)); Text("Удалить профиль")
    }
}
