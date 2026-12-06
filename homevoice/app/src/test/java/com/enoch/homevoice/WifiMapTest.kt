package com.enoch.homevoice

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.random.Random

/**
 * Three rooms: the office and kitchen share mesh node A (so the connected
 * node can't tell them apart), the bedroom is near node C. Each node shows two
 * addresses, one per band.
 */
class WifiMapTest {
    private val rnd = Random(7)

    private fun around(base: Reading, spread: Int = 3): Reading =
        base.mapValues { (_, v) -> v + rnd.nextInt(-spread, spread + 1) }

    private val officeBase = mapOf("a2" to -45, "a5" to -50, "b2" to -70, "b5" to -76)
    private val kitchenBase = mapOf("a2" to -60, "a5" to -67, "b2" to -62, "b5" to -66, "c2" to -84)
    private val bedroomBase = mapOf("a2" to -80, "b2" to -72, "b5" to -79, "c2" to -48, "c5" to -53)

    private val rooms = listOf(
        Room("Office", samples = List(20) { around(officeBase) }),
        Room("Kitchen", samples = List(20) { around(kitchenBase) }),
        Room("Bedroom", samples = List(20) { around(bedroomBase) }),
        Room("Garage"), // not mapped: ignored
    )

    @Test
    fun recognizes_each_mapped_room() {
        repeat(10) {
            assertEquals("Office", WifiMap.match(rooms, around(officeBase, 4)).room)
            assertEquals("Kitchen", WifiMap.match(rooms, around(kitchenBase, 4)).room)
            assertEquals("Bedroom", WifiMap.match(rooms, around(bedroomBase, 4)).room)
        }
    }

    @Test
    fun halfway_between_two_rooms_is_unsure() {
        val between = officeBase.keys.union(kitchenBase.keys).associateWith { id ->
            ((officeBase[id] ?: WifiMap.FLOOR) + (kitchenBase[id] ?: WifiMap.FLOOR)) / 2
        }
        val m = WifiMap.match(rooms, between)
        assertNull(m.room)
        assertTrue(m.how, m.how.contains("between") || m.how.contains("off"))
    }

    @Test
    fun somewhere_unmapped_is_not_a_room() {
        // Out in the yard: everything faint.
        val m = WifiMap.match(rooms, mapOf("a2" to -88, "b2" to -86, "c2" to -90))
        assertNull(m.room)
        assertTrue(m.how, m.how.contains("off"))
    }

    @Test
    fun a_neighbors_router_changes_nothing() {
        val r = around(officeBase) + ("neighbor" to -40)
        assertEquals("Office", WifiMap.match(rooms, r).room)
        assertNull(WifiMap.match(rooms, mapOf("neighbor" to -40)).room)
    }

    /**
     * Same spot on two floors: node A and B downstairs, node C upstairs. The
     * floor between costs each node 10 to 20 dB, so the two rooms read
     * differently even though they're stacked.
     */
    @Test
    fun stacked_rooms_on_different_floors_are_told_apart() {
        val kitchen = mapOf("a2" to -55, "a5" to -61, "b2" to -63, "b5" to -70, "c2" to -79, "c5" to -86)
        val loft = mapOf("a2" to -71, "a5" to -80, "b2" to -77, "b5" to -86, "c2" to -54, "c5" to -60)
        val house = listOf(
            Room("Kitchen", samples = List(20) { around(kitchen) }),
            Room("Loft", samples = List(20) { around(loft) }),
        )
        repeat(20) {
            assertEquals("Kitchen", WifiMap.match(house, around(kitchen, 4)).room)
            assertEquals("Loft", WifiMap.match(house, around(loft, 4)).room)
        }
    }

    /**
     * Only the loft is mapped, and thoroughly. Standing in the unmapped office
     * below must not count as the loft just because nothing else competes.
     */
    @Test
    fun one_big_mapped_room_does_not_claim_the_whole_house() {
        // The loft: walked end to end, so its readings range widely but densely.
        val loft = List(60) { i ->
            val t = i / 59.0 // position along the loft
            around(mapOf("c2" to (-45 - 20 * t).toInt(), "c5" to (-50 - 22 * t).toInt(), "a2" to (-78 + 8 * t).toInt(),
                "b2" to (-80 + 6 * t).toInt()), 2)
        }
        val house = listOf(Room("Loft", samples = loft), Room("Office"))
        assertTrue(WifiMap.tolerance(loft) < WifiMap.MAX_DISTANCE)
        // Anywhere in the loft still counts.
        repeat(10) {
            val t = rnd.nextDouble()
            val r = around(mapOf("c2" to (-45 - 20 * t).toInt(), "c5" to (-50 - 22 * t).toInt(), "a2" to (-78 + 8 * t).toInt(),
                "b2" to (-80 + 6 * t).toInt()), 2)
            assertEquals("Loft", WifiMap.match(house, r).room)
        }
        // The office downstairs, near node A: nothing like the loft.
        val office = mapOf("a2" to -52, "a5" to -58, "b2" to -71, "c2" to -79, "c5" to -88)
        val m = WifiMap.match(house, office)
        assertNull(m.how, m.room)
        // Near the stairs, a bit like the loft's far end, but not within its tolerance.
        assertNull(WifiMap.match(house, mapOf("c2" to -70, "c5" to -76, "a2" to -64, "b2" to -68)).room)
    }

    @Test
    fun tolerance_follows_how_tight_the_map_is() {
        val tight = List(20) { around(mapOf("a" to -50, "b" to -70), 1) }
        val loose = List(20) { around(mapOf("a" to -50, "b" to -70), 8) }
        assertTrue(WifiMap.tolerance(tight) < WifiMap.tolerance(loose))
        assertEquals(WifiMap.MIN_TOLERANCE, WifiMap.tolerance(tight), 0.01)
        assertEquals(WifiMap.MAX_DISTANCE, WifiMap.tolerance(tight.take(3)), 0.01)
    }

    @Test
    fun no_maps_means_no_answer() {
        assertEquals("no mapped rooms", WifiMap.match(listOf(Room("Office")), officeBase).how)
    }

    @Test
    fun ranges_show_weakest_to_strongest_per_access_point() {
        val r = WifiMap.ranges(listOf(mapOf("a" to -50, "b" to -70), mapOf("a" to -44, "b" to -75)))
        assertEquals(listOf("a" to (-50..-44), "b" to (-75..-70)), r)
    }

    @Test
    fun distance_counts_unheard_access_points_as_the_floor() {
        assertEquals(0.0, WifiMap.distance(mapOf("a" to -50), mapOf("a" to -50)), 0.001)
        // b heard only on one side: -60 vs floor -95 = 35, a differs by 5.
        val d = WifiMap.distance(mapOf("a" to -50, "b" to -60), mapOf("a" to -55))
        assertEquals(Math.sqrt((25.0 + 35.0 * 35.0) / 2), d, 0.001)
    }

    @Test
    fun trusted_home_network_notices_unmapped_mesh_node() {
        // Family Room only heard node A; Office also hears desk node D loud and clear.
        val familySamples = List(10) { around(mapOf("a2" to -58, "a5" to -64), 2) }
        val house = listOf(Room("Family Room", samples = familySamples), Room("Office"))
        val officeDesk = mapOf("a2" to -59, "a5" to -65, "d5" to -46)

        // When scanned on the home SSID (trustedNetwork = true), D's strong signal
        // prevents Family Room from falsely claiming the unmapped Office.
        assertNull(WifiMap.match(house, officeDesk, trustedNetwork = true).room)
    }

    @Test
    fun correcting_unmapped_room_explains_and_teaches_it() {
        val familyBase = mapOf("a2" to -58, "a5" to -64, "b2" to -66)
        val officeDesk = mapOf("a2" to -61, "a5" to -68, "b2" to -62)
        val initial = listOf(
            Room("Family Room", samples = List(10) { around(familyBase, 2) }),
            Room("Office"),
        )
        val before = WifiMap.match(initial, officeDesk, trustedNetwork = true)
        assertEquals("Family Room", before.room)

        val c = WifiMap.correct(
            rooms = initial,
            actualRoom = "Office",
            guessedRoom = before.room,
            reading = officeDesk,
            scanFresh = true,
            scanAgeMs = 500,
        )
        assertTrue(c.savedScan)
        assertTrue(c.whyWrong, c.whyWrong.contains("no saved Wi-Fi scans"))
        assertEquals("Office", WifiMap.match(c.rooms, officeDesk, trustedNetwork = true).room)
    }

    @Test
    fun correcting_prunes_stray_overlapping_scans_from_wrong_room() {
        val familyCore = mapOf("a2" to -48, "a5" to -52, "b5" to -78)
        val officeSpot = mapOf("a2" to -68, "a5" to -74, "b5" to -50)
        // Family Room accidentally recorded 2 doorway scans right outside Office.
        val familyWithStrays = List(10) { around(familyCore, 2) } + listOf(
            officeSpot,
            officeSpot.mapValues { it.value + 1 },
        )
        val initial = listOf(
            Room("Family Room", samples = familyWithStrays),
            Room("Office", samples = List(5) { around(mapOf("a2" to -74, "a5" to -80, "b5" to -58), 2) }),
        )
        assertEquals("Family Room", WifiMap.match(initial, officeSpot, trustedNetwork = true).room)

        val c = WifiMap.correct(
            rooms = initial,
            actualRoom = "Office",
            guessedRoom = "Family Room",
            reading = officeSpot,
            scanFresh = true,
            scanAgeMs = 1_000,
        )
        assertTrue(c.savedScan)
        assertTrue(c.whyWrong, c.whyWrong.contains("Family Room"))
        assertTrue(c.actionTaken, c.actionTaken.contains("removed 2 overlapping"))
        assertEquals("Office", WifiMap.match(c.rooms, officeSpot, trustedNetwork = true).room)
        // Family Room still matches inside Family Room.
        assertEquals("Family Room", WifiMap.match(c.rooms, familyCore, trustedNetwork = true).room)
    }

    @Test
    fun stale_throttled_scan_is_not_saved_into_wrong_room_by_default() {
        val familySpot = mapOf("a2" to -50, "a5" to -55)
        val initial = listOf(
            Room("Family Room", samples = List(8) { around(familySpot, 2) }),
            Room("Office"),
        )
        val c = WifiMap.correct(
            rooms = initial,
            actualRoom = "Office",
            guessedRoom = "Family Room",
            reading = familySpot,
            scanFresh = false,
            scanAgeMs = 42_000L,
        )
        assertFalse(c.savedScan)
        assertTrue(c.whyWrong, c.whyWrong.contains("42s"))
        assertTrue(c.rooms.first { it.name == "Office" }.samples.isEmpty())
    }
}
