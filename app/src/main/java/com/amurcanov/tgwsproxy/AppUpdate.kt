package com.amurcanov.tgwsproxy

import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import org.json.JSONTokener
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL

const val UPDATE_CHECK_NEVER = -1
const val DEFAULT_UPDATE_CHECK_INTERVAL_HOURS = 12

private const val UPDATE_LOG_TAG = "TgWsProxy"
private val stableVersionPattern = Regex("[0-9]+(?:\\.[0-9]+)*")
private val releaseVersionCodePattern = Regex("(?im)^\\h*versionCode\\h*:\\h*(.*?)\\h*$")

data class AppReleaseInfo(
    val versionTag: String,
    val releaseUrl: String,
    val source: RemoteVersionSource,
    val versionCode: Int? = null
) {
    fun isAvailable(): Boolean =
        isUpdateAvailable(BuildConfig.VERSION_NAME, BuildConfig.VERSION_CODE, versionTag, versionCode)
}

enum class RemoteVersionSource {
    Release,
    Tag
}

internal enum class UpdateCheckStatus {
    NotChecked,
    Checked,
    NoStableRelease,
    Failed
}

internal data class UpdateState(
    val status: UpdateCheckStatus = UpdateCheckStatus.NotChecked,
    val checkedAt: Long = 0L,
    val release: AppReleaseInfo? = null
)

internal data class UpdateHttpResponse(val status: Int, val body: String = "")

internal class GitHubUpdateClient(
    private val releaseRepo: String,
    private val get: (String) -> UpdateHttpResponse
) {
    fun check(): UpdateState {
        val latest = get("/releases/latest")
        return try {
            when (latest.status) {
                200 -> {
                    val json = parseGitHubJson<JSONObject>(latest.body)
                    if (json.isUnpublished()) checkReleaseList() else {
                        json.releaseInfo(releaseRepo)?.let { UpdateState(UpdateCheckStatus.Checked, release = it) }
                            ?: UpdateState(UpdateCheckStatus.Failed)
                    }
                }
                404 -> checkReleaseList()
                else -> UpdateState(UpdateCheckStatus.Failed)
            }
        } catch (e: JSONException) {
            UpdateState(UpdateCheckStatus.Failed)
        }
    }

    private fun checkReleaseList(): UpdateState {
        val response = get("/releases?per_page=30")
        if (response.status != 200) return UpdateState(UpdateCheckStatus.Failed)
        val releases = parseGitHubJson<JSONArray>(response.body)
        var best: AppReleaseInfo? = null
        for (index in 0 until releases.length()) {
            val json = releases.getJSONObject(index)
            if (json.isUnpublished()) continue
            val release = json.releaseInfo(releaseRepo)
            if (release == null) {
                if (isStableReleaseTag(json.getString("tag_name"))) return UpdateState(UpdateCheckStatus.Failed)
                continue
            }
            if (best == null || isNewerVersion(best.versionTag, release.versionTag)) best = release
        }
        return if (best == null) UpdateState(UpdateCheckStatus.NoStableRelease)
        else UpdateState(UpdateCheckStatus.Checked, release = best)
    }
}

private inline fun <reified T> parseGitHubJson(body: String): T {
    val parser = JSONTokener(body)
    val value = parser.nextValue()
    if (value !is T || parser.nextClean() != '\u0000') throw JSONException("Unexpected release response")
    return value
}

private fun JSONObject.isUnpublished(): Boolean = getBoolean("draft") || getBoolean("prerelease")

private fun JSONObject.releaseInfo(repo: String): AppReleaseInfo? {
    val rawTag = getString("tag_name").trim()
    if (!isStableReleaseTag(rawTag)) return null
    val expectedUrl = "https://github.com/$repo/releases/tag/$rawTag"
    if (optString("html_url") != expectedUrl) return null
    val versionCodeFields = releaseVersionCodePattern.findAll(optString("body")).iterator()
    val versionCode = if (versionCodeFields.hasNext()) {
        val code = versionCodeFields.next().groupValues[1].toIntOrNull()
        if (code == null || code !in 1..2_100_000_000 || versionCodeFields.hasNext()) return null
        code
    } else null
    val tag = "v" + rawTag.removePrefix("v").removePrefix("V")
    return AppReleaseInfo(tag, expectedUrl, RemoteVersionSource.Release, versionCode)
}

fun isStableReleaseTag(version: String): Boolean = versionParts(version).isNotEmpty()

private fun versionParts(version: String): List<Int> {
    val normalized = version.trim().removePrefix("v").removePrefix("V")
    if (!stableVersionPattern.matches(normalized)) return emptyList()
    return normalized.split('.').map { it.toIntOrNull() ?: return emptyList() }
}

fun isNewerVersion(local: String, remote: String): Boolean {
    val localParts = versionParts(local)
    val remoteParts = versionParts(remote)
    if (localParts.isEmpty() || remoteParts.isEmpty()) return false
    for (index in 0 until maxOf(localParts.size, remoteParts.size)) {
        val left = localParts.getOrElse(index) { 0 }
        val right = remoteParts.getOrElse(index) { 0 }
        if (left != right) return right > left
    }
    return false
}

fun isUpdateAvailable(localName: String, localCode: Int, remoteName: String, remoteCode: Int?): Boolean {
    if (!isStableReleaseTag(remoteName) || isNewerVersion(remoteName, localName)) return false
    return if (remoteCode != null && localCode > 0) remoteCode > localCode
    else isNewerVersion(localName, remoteName)
}

internal object AppUpdateChecker {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val progress = MutableStateFlow(false)
    val checking = progress.asStateFlow()
    private var job: Job? = null
    private val client = GitHubUpdateClient(BuildConfig.RELEASE_REPO, ::getGitHubRelease)
    private var cooldownUntil = 0L

    @Synchronized
    fun check(settingsStore: SettingsStore) {
        if (job != null || BuildConfig.RELEASE_REPO.isBlank()) return
        progress.value = true
        job = scope.launch {
            try {
                val state = try {
                    client.check()
                } catch (e: IOException) {
                    Log.w(UPDATE_LOG_TAG, "Update check failed", e)
                    UpdateState(UpdateCheckStatus.Failed)
                }
                settingsStore.saveUpdateState(state.copy(checkedAt = System.currentTimeMillis()))
                Log.i(UPDATE_LOG_TAG, "Update check: status=${state.status} remote=${state.release?.versionTag.orEmpty()}")
            } catch (e: IOException) {
                Log.w(UPDATE_LOG_TAG, "Could not save update state", e)
            } finally {
                synchronized(this@AppUpdateChecker) {
                    job = null
                    progress.value = false
                }
            }
        }
    }

    private fun getGitHubRelease(path: String): UpdateHttpResponse {
        val now = System.currentTimeMillis()
        if (now < cooldownUntil) return UpdateHttpResponse(429)
        val url = URL("https://api.github.com/repos/${BuildConfig.RELEASE_REPO}$path")
        val connection = url.openConnection() as HttpURLConnection
        return try {
            connection.useCaches = false
            connection.instanceFollowRedirects = false
            connection.setRequestProperty("Accept", "application/vnd.github+json")
            connection.setRequestProperty("X-GitHub-Api-Version", "2022-11-28")
            connection.setRequestProperty("User-Agent", "TGWSProxyAndroid/${BuildConfig.VERSION_NAME}")
            connection.connectTimeout = 8_000
            connection.readTimeout = 8_000
            val status = connection.responseCode
            if (status == 403 || status == 429) {
                val retryAfter = connection.getHeaderField("Retry-After")?.toLongOrNull()
                    ?.takeIf { it in 1..86_400 }?.let { now + it * 1000L }
                val rateLimitReset = connection.getHeaderField("X-RateLimit-Reset")?.toLongOrNull()
                    ?.takeIf { it in (now / 1000 + 1)..(now / 1000 + 86_400) }?.let { it * 1000L }
                cooldownUntil = listOfNotNull(retryAfter, rateLimitReset).maxOrNull() ?: now + 5 * 60_000L
            }
            val body = if (status == 200) connection.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
                else "".also { connection.errorStream?.close() }
            UpdateHttpResponse(status, body)
        } finally {
            connection.disconnect()
        }
    }
}
