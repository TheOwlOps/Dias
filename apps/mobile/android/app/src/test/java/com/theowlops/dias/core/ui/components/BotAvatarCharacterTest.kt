package com.theowlops.dias.core.ui.components

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Danh tính nhân vật Rogue trên Android khớp desktop/PWA. */
class BotAvatarCharacterTest {
    @Test
    fun castHasThirtyCharacters() {
        assertEquals(30, ROGUE_CHARACTERS.size)
        assertEquals(30, ROGUE_CHARACTERS.map { it.id }.toSet().size)
    }

    @Test
    fun pinnedCharacterIdIsWornVerbatim() {
        assertEquals("daruma-do", botCharacter("bot_a", "daruma-do").id)
        assertEquals("be-cut", botCharacter("bot_b", "be-cut").id)
    }

    @Test
    fun legacyVariantSeedsOneFixedCharacter() {
        // Cùng variant cũ -> cùng con, bất kể bot id (khớp desktop:
        // "squircle.attentive" -> be-cut).
        assertEquals("be-cut", botCharacter("bot_a", "squircle.attentive").id)
        assertEquals(
            botCharacter("bot_a", "blob.neutral.crown").id,
            botCharacter("bot_z", "blob.neutral.crown").id,
        )
    }

    @Test
    fun hashDrawIsDeterministicAndCoversCast() {
        val seen = mutableSetOf<String>()
        for (i in 0 until 3000) {
            val c = botCharacter("bot_$i")
            assertEquals(c.id, botCharacter("bot_$i").id)
            seen.add(c.id)
        }
        assertEquals(30, seen.size)
        assertTrue(botCharacter("diasi").shapes.isNotEmpty())
    }
}
