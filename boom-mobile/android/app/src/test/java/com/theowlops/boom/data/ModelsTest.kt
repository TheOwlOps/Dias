package com.theowlops.boom.data

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Unit tests for the pure helpers in [Models.kt]. No Android framework is
 * involved, so these run on the plain JVM test task.
 */
class ModelsTest {

    @Test
    fun `normalizeBaseUrl trims and adds scheme and trailing slash`() {
        assertEquals(
            "http://192.168.1.10:18080/",
            "  192.168.1.10:18080 ".normalizeBaseUrl(),
        )
    }

    @Test
    fun `normalizeBaseUrl keeps https and adds a trailing slash`() {
        assertEquals(
            "https://example.com:18080/",
            "https://example.com:18080".normalizeBaseUrl(),
        )
    }

    @Test
    fun `normalizeBaseUrl keeps an existing trailing slash`() {
        assertEquals(
            "http://10.0.2.2:18080/",
            "http://10.0.2.2:18080/".normalizeBaseUrl(),
        )
    }

    @Test
    fun `normalizeBaseUrl falls back to the default on blank input`() {
        assertEquals(DEFAULT_SERVER_URL, "   ".normalizeBaseUrl())
        assertEquals(DEFAULT_SERVER_URL, "".normalizeBaseUrl())
    }
}
