package com.amurcanov.tgwsproxy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatePolicyTest {
    @Test
    fun newerStableVersionIsAvailable() {
        assertTrue(isNewerVersion("1.0.0", "1.1.0"))
        assertTrue(isNewerVersion("v1.0.0", "v1.1.0"))
        assertTrue(isNewerVersion("1.9.0", "1.10.0"))
    }

    @Test
    fun sameOrOlderVersionIsNotAnUpdate() {
        assertFalse(isNewerVersion("1.1.0", "1.1.0"))
        assertFalse(isNewerVersion("1.1.0", "1.0.9"))
        assertFalse(isNewerVersion("v1.1.0", "1.1.0"))
    }

    @Test
    fun prereleaseAndInvalidTagsAreNotOffered() {
        assertTrue(isStableReleaseTag("v1.1.0"))
        assertFalse(isStableReleaseTag("1.1.0-beta"))
        assertFalse(isStableReleaseTag("1.1.0-rc.1"))
        assertFalse(isNewerVersion("1.0.0", "1.2.0-beta"))
        assertFalse(isNewerVersion("1.1.0", "not-a-version"))
        assertFalse(isNewerVersion("", "1.1.0"))
    }

    @Test
    fun versionCodeOverridesTheDisplayNameWhenPresent() {
        assertTrue(isUpdateAvailable("1.1.0", 1250, "1.1.0", 1251))
        assertFalse(isUpdateAvailable("1.1.0", 1251, "1.2.0", 1251))
        assertTrue(isUpdateAvailable("1.0.0", 1250, "1.1.0", null))
    }

    @Test
    fun githubLatestJsonRejectsDraftPrereleaseAndBadPayload() {
        val stable = """
            {"tag_name":"v1.1.0","name":"1.1.0","draft":false,"prerelease":false,
             "html_url":"https://github.com/example/app/releases/tag/v1.1.0",
             "published_at":"2026-11-24T00:00:00Z","body":"versionCode: 1251"}
        """.trimIndent()
        val parsed = stableReleaseFromGithubLatest(stable)
        assertEquals("v1.1.0", parsed?.versionTag)
        assertEquals(1251, parsed?.versionCode)
        assertTrue(parsed?.releaseUrl?.startsWith("https://") == true)

        assertNull(stableReleaseFromGithubLatest("""{"tag_name":"v1.2.0","draft":true,"prerelease":false,"html_url":"https://github.com/example/app/releases/tag/v1.2.0"}"""))
        assertNull(stableReleaseFromGithubLatest("""{"tag_name":"v1.2.0-beta","draft":false,"prerelease":true,"html_url":"https://github.com/example/app/releases/tag/v1.2.0-beta"}"""))
        assertNull(stableReleaseFromGithubLatest("not-json"))
    }

    @Test
    fun httpFailuresStayDistinctAndDoNotLookSuccessful() {
        assertEquals("forbidden", updateHttpFailure(403))
        assertEquals("rate_limited", updateHttpFailure(429))
        assertEquals("not_found", updateHttpFailure(404))
        assertEquals("unavailable", updateHttpFailure(500))
        assertEquals("ok", updateHttpFailure(200))
    }
}
