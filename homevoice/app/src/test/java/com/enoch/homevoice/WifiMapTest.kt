package com.enoch.homevoice

import org.junit.Assert.assertEquals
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
}
