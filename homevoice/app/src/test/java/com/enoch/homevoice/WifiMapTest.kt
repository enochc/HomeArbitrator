package com.enoch.homevoice

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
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

    private fun mappedRoom(name: String, readings: List<Reading>): Room =
        WifiMap.mergeAll(Room(name), readings)

    private val officeBase = mapOf("a2" to -45, "a5" to -50, "b2" to -70, "b5" to -76)
    private val kitchenBase = mapOf("a2" to -60, "a5" to -67, "b2" to -62, "b5" to -66, "c2" to -84)
    private val bedroomBase = mapOf("a2" to -80, "b2" to -72, "b5" to -79, "c2" to -48, "c5" to -53)

    private val rooms = listOf(
        mappedRoom("Office", List(20) { around(officeBase) }),
        mappedRoom("Kitchen", List(20) { around(kitchenBase) }),
        mappedRoom("Bedroom", List(20) { around(bedroomBase) }),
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
    fun halfway_between_two_rooms_is_unsure_but_offers_closest() {
        val between = officeBase.keys.union(kitchenBase.keys).associateWith { id ->
            ((officeBase[id] ?: WifiMap.FLOOR) + (kitchenBase[id] ?: WifiMap.FLOOR)) / 2
        }
        val m = WifiMap.match(rooms, between)
        assertNull(m.room)
        assertNotNull(m.closest)
        assertTrue(m.closest!!.room in setOf("Office", "Kitchen"))
        assertTrue(m.how, m.how.contains("closest is"))
    }

    @Test
    fun somewhere_unmapped_is_not_an_automatic_match_but_reports_closest() {
        // Out in the yard: everything faint.
        val m = WifiMap.match(rooms, mapOf("a2" to -88, "b2" to -86, "c2" to -90))
        assertNull(m.room)
        assertNotNull(m.closest)
        assertTrue(m.how, m.how.contains("allows"))
    }

    @Test
    fun a_neighbors_router_changes_nothing() {
        val r = around(officeBase) + ("neighbor" to -40)
        assertEquals("Office", WifiMap.match(rooms, r).room)
        val onlyNeighbor = WifiMap.match(rooms, mapOf("neighbor" to -40))
        assertNull(onlyNeighbor.room)
        assertNull(onlyNeighbor.closest)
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
            mappedRoom("Kitchen", List(20) { around(kitchen) }),
            mappedRoom("Loft", List(20) { around(loft) }),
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
        val loftReadings = List(60) { i ->
            val t = i / 59.0
            around(
                mapOf(
                    "c2" to (-45 - 20 * t).toInt(),
                    "c5" to (-50 - 22 * t).toInt(),
                    "a2" to (-78 + 8 * t).toInt(),
                    "b2" to (-80 + 6 * t).toInt(),
                ),
                2,
            )
        }
        val loftRoom = mappedRoom("Loft", loftReadings)
        val house = listOf(loftRoom, Room("Office"))
        assertTrue(WifiMap.tolerance(loftRoom) < WifiMap.MAX_DISTANCE)
        // Anywhere in the loft still counts.
        repeat(10) {
            val t = rnd.nextDouble()
            val r = around(
                mapOf(
                    "c2" to (-45 - 20 * t).toInt(),
                    "c5" to (-50 - 22 * t).toInt(),
                    "a2" to (-78 + 8 * t).toInt(),
                    "b2" to (-80 + 6 * t).toInt(),
                ),
                2,
            )
            assertEquals("Loft", WifiMap.match(house, r).room)
        }
        // The office downstairs, near node A: nothing like the loft.
        val office = mapOf("a2" to -52, "a5" to -58, "b2" to -71, "c2" to -79, "c5" to -88)
        assertNull(WifiMap.match(house, office).room)
        // Near the stairs: outside Loft's tolerance, but Loft is offered as closest.
        val stairs = WifiMap.match(house, mapOf("c2" to -70, "c5" to -76, "a2" to -64, "b2" to -68))
        assertNull(stairs.room)
        assertEquals("Loft", stairs.closest?.room)
    }

    @Test
    fun tolerance_follows_how_tight_the_profile_is() {
        val tight = mappedRoom("Tight", List(20) { around(mapOf("a" to -50, "b" to -70), 1) })
        val loose = mappedRoom("Loose", List(20) { around(mapOf("a" to -50, "b" to -70), 8) })
        val sparse = mappedRoom("Sparse", List(2) { around(mapOf("a" to -50, "b" to -70), 1) })
        assertTrue(WifiMap.tolerance(tight) < WifiMap.tolerance(loose))
        assertEquals(WifiMap.MAX_DISTANCE, WifiMap.tolerance(sparse), 0.01)
    }

    @Test
    fun profile_stays_fixed_size_across_many_scans() {
        var office = Room("Office")
        repeat(200) {
            office = WifiMap.merge(office, around(officeBase, 4))
        }
        assertEquals(200, office.scans)
        // Only the 4 access point bands exist in storage regardless of scan count.
        assertEquals(4, office.bands.size)
    }

    @Test
    fun no_maps_means_no_answer() {
        val m = WifiMap.match(listOf(Room("Office")), officeBase)
        assertNull(m.room)
        assertNull(m.closest)
        assertEquals("no mapped rooms", m.how)
    }

    @Test
    fun distance_counts_unheard_access_points_as_the_floor() {
        assertEquals(0.0, WifiMap.distance(mapOf("a" to -50), mapOf("a" to -50)), 0.001)
        val d = WifiMap.distance(mapOf("a" to -50, "b" to -60), mapOf("a" to -55))
        assertEquals(Math.sqrt((25.0 + 35.0 * 35.0) / 2), d, 0.001)
    }

    @Test
    fun trusted_home_network_notices_unmapped_mesh_node() {
        val family = mappedRoom("Family Room", List(10) { around(mapOf("a2" to -58, "a5" to -64), 2) })
        val house = listOf(family, Room("Office"))
        val officeDesk = mapOf("a2" to -59, "a5" to -65, "d5" to -46)

        val m = WifiMap.match(house, officeDesk, trustedNetwork = true)
        assertNull(m.room)
        assertEquals("Family Room", m.closest?.room)
    }

    @Test
    fun confirming_closest_or_correcting_wrong_room_updates_profile() {
        val familyBase = mapOf("a2" to -58, "a5" to -64, "b2" to -66)
        val officeDesk = mapOf("a2" to -61, "a5" to -68, "b2" to -62)
        val initial = listOf(
            mappedRoom("Family Room", List(10) { around(familyBase, 2) }),
            Room("Office"),
        )
        val before = WifiMap.match(initial, officeDesk, trustedNetwork = true)
        assertEquals("Family Room", before.room)

        // User selects Office instead: explains why Family Room matched, and teaches Office.
        val c = WifiMap.correct(
            rooms = initial,
            actualRoom = "Office",
            guessedRoom = before.room,
            reading = officeDesk,
            scanFresh = true,
            scanAgeMs = 500,
        )
        assertTrue(c.savedScan)
        assertTrue(c.whyWrong, c.whyWrong.contains("no Wi-Fi profile"))
        assertEquals("Office", WifiMap.match(c.rooms, officeDesk, trustedNetwork = true).room)
    }

    @Test
    fun confirming_out_of_spread_closest_spot_expands_room_to_cover_it() {
        val desk = mapOf("a2" to -48, "a5" to -52, "b5" to -76)
        val farCorner = mapOf("a2" to -58, "a5" to -64, "b5" to -68)
        val initial = listOf(mappedRoom("Office", List(12) { around(desk, 2) }))

        // Far corner isn't an automatic match yet, but Office is offered as closest.
        val before = WifiMap.match(initial, farCorner, trustedNetwork = true)
        assertNull(before.room)
        assertEquals("Office", before.closest?.room)

        // User confirms Office: Office's spread widens to recognize the far corner.
        val c = WifiMap.correct(
            rooms = initial,
            actualRoom = "Office",
            guessedRoom = before.room,
            reading = farCorner,
            scanFresh = true,
            scanAgeMs = 500,
        )
        assertTrue(c.savedScan)
        assertEquals("Office", WifiMap.match(c.rooms, farCorner, trustedNetwork = true).room)
        assertEquals("Office", WifiMap.match(c.rooms, desk, trustedNetwork = true).room)
    }
}
