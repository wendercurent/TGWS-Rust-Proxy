package com.amurcanov.tgwsproxy

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatePolicyTest {
    private val repo = "example/app"

    private fun release(
        tag: String = "v1.1.0",
        body: String = "Change notes.\nversionCode: 1251",
        draft: Boolean = false,
        prerelease: Boolean = false
    ): String = JSONObject()
        .put("tag_name", tag)
        .put("html_url", "https://github.com/$repo/releases/tag/$tag")
        .put("body", body)
        .put("draft", draft)
        .put("prerelease", prerelease)
        .toString()

    @Test
    fun stablePatchOffersTheReleasePageRegardlessOfApkNames() {
        val client = GitHubUpdateClient(repo) {
            val body = "[Universal](https://github.com/$repo/releases/download/v1.3.2/TGWS-1.3.2-Universal.apk)\nversionCode: 1257"
            UpdateHttpResponse(200, release(tag = "v1.3.2", body = body))
        }
        val update = requireNotNull(client.check().release)
        assertEquals("https://github.com/$repo/releases/tag/v1.3.2", update.releaseUrl)
        assertEquals(1257, update.versionCode)
        val previous = listOf("1.2.0" to 1252, "1.3.0" to 1254, "1.3.0" to 1255, "1.3.1" to 1256)
        for ((name, code) in previous) {
            assertTrue(isUpdateAvailable(name, code, update.versionTag, update.versionCode))
        }
        assertFalse(isUpdateAvailable("1.3.2", 1257, update.versionTag, update.versionCode))
    }

    @Test
    fun sameNameHotfixNeedsStableTagAndHigherCode() {
        val client = GitHubUpdateClient(repo) {
            UpdateHttpResponse(200, release(tag = "1.3.0", body = "Hotfix 1\nversionCode: 1255"))
        }
        val update = requireNotNull(client.check().release)
        assertTrue(isUpdateAvailable("1.3.0", 1254, update.versionTag, update.versionCode))
        assertFalse(isUpdateAvailable("1.3.0", 1255, update.versionTag, update.versionCode))
        assertFalse(isUpdateAvailable("1.3.0", 1254, "v1.3.0-hotfix1", 1255))
    }

    @Test
    fun versionsCompareNumericallyAndIgnoreUnstableTags() {
        assertTrue(isNewerVersion("1.0.0", "1.1.0"))
        assertTrue(isNewerVersion("1.1.0", "1.1.1"))
        assertTrue(isNewerVersion("1.9.0", "1.10.0"))
        assertFalse(isNewerVersion("v1.1.0", "1.1.0"))
        assertFalse(isNewerVersion("1.1.0", "1.0.9"))
        assertFalse(isNewerVersion("1.0.0", "1.2.0-beta"))
        assertFalse(isNewerVersion("1.0.0", "1.9999999999999.0"))
        assertFalse(isNewerVersion("unknown", "1.1.0"))
    }

    @Test
    fun versionCodePreventsIncompatibleUpdatesAndOlderTagsAreNeverOffered() {
        assertTrue(isUpdateAvailable("1.0.0", 1250, "1.1.0", 1251))
        assertFalse(isUpdateAvailable("1.1.0", 1251, "1.1.0", 1251))
        assertTrue(isUpdateAvailable("1.1.0", 1251, "1.1.1", 1252))
        assertTrue(isUpdateAvailable("1.1.0", 1250, "1.1.0", 1251))
        assertFalse(isUpdateAvailable("1.1.0", 1251, "1.2.0", 1251))
        assertFalse(isUpdateAvailable("1.1.0", 1251, "1.2.0", 1250))
        assertFalse(isUpdateAvailable("1.1.0", 1251, "1.0.0", 1252))
        assertTrue(isUpdateAvailable("1.0.0", 1250, "1.1.0", null))
    }

    @Test
    fun readsPublicStableReleaseAndMultilineVersionCode() {
        val client = GitHubUpdateClient(repo) { path ->
            assertEquals("/releases/latest", path)
            UpdateHttpResponse(200, release(body = "Notes\r\nversionCode: 1251\r\nSecond paragraph\nversionCode: 1251"))
        }
        val state = client.check()
        assertEquals(UpdateCheckStatus.Checked, state.status)
        assertEquals("v1.1.0", state.release?.versionTag)
        assertEquals(1251, state.release?.versionCode)
        assertEquals("https://github.com/example/app/releases/tag/v1.1.0", state.release?.releaseUrl)
    }

    @Test
    fun latest404WithPublicListOfOnlyDraftsAndPrereleasesMeansNoStableRelease() {
        val client = GitHubUpdateClient(repo) { path ->
            if (path == "/releases/latest") UpdateHttpResponse(404)
            else UpdateHttpResponse(200, "[${release(draft = true)},${release(prerelease = true)}]")
        }
        assertEquals(UpdateCheckStatus.NoStableRelease, client.check().status)
    }

    @Test
    fun latestUnpublishedFallsBackToHighestStableVersion() {
        val client = GitHubUpdateClient(repo) { path ->
            if (path == "/releases/latest") UpdateHttpResponse(200, release(prerelease = true))
            else UpdateHttpResponse(200, "[${release("v1.9.0")},${release("v1.10.0")},${release("v2.0.0", draft = true)}]")
        }
        assertEquals("v1.10.0", client.check().release?.versionTag)
    }

    @Test
    fun unauthorizedRateLimitedPrivateAndServerErrorsStayFailures() {
        for (status in listOf(403, 404, 429, 500)) {
            val requests = mutableListOf<String>()
            val client = GitHubUpdateClient(repo) { path ->
                requests.add(path)
                UpdateHttpResponse(status)
            }
            assertEquals(UpdateCheckStatus.Failed, client.check().status)
            assertEquals(if (status == 404) 2 else 1, requests.size)
        }
    }

    @Test
    fun malformedJsonInvalidCodesAndUnrelatedDownloadUrlsStayFailures() {
        val responses = listOf(
            "not-json",
            "{",
            release() + "trailing content",
            release(body = "versionCode: 0"),
            release(body = "versionCode: 1251\nversionCode: 1252"),
            release().replace("github.com", "unrelated.example")
        )
        for (body in responses) {
            val client = GitHubUpdateClient(repo) { UpdateHttpResponse(200, body) }
            assertEquals(UpdateCheckStatus.Failed, client.check().status)
        }
    }
}
