package com.enoch.arbitrator

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Heights in metres, read once a second. 1 m is about 0.12 hPa. */
class StairTrackerTest {
    private val second = 1_000_000_000L
    private var t = 0

    /** Reads each height, and the second at which a climb without steps was seen. */
    private fun StairTracker.read(heights: List<Double>): Int? {
        for ((i, m) in heights.withIndex()) {
            add(++t * second, (1000.0 - m * 0.12).toFloat())
            val from = missedClimb() ?: continue
            rememberHeight()
            startWalk(from)
            return i + 1
        }
        return null
    }

    private fun still(m: Double, seconds: Int) = List(seconds) { m }

    private fun ramp(from: Double, to: Double, seconds: Int) = List(seconds) { from + (to - from) * (it + 1) / seconds }

    /** The second at which the phone was back at its height, or null. */
    private fun StairTracker.back(heights: List<Double>): Int? {
        for ((i, m) in heights.withIndex()) {
            add(++t * second, (1000.0 - m * 0.12).toFloat())
            if (backAtHeight()) return i + 1
        }
        return null
    }

    @Test
    fun aFlightWithoutStepsIsSeenOnTheWay() {
        for (seconds in listOf(5, 10, 15)) {
            t = 0
            val seen = StairTracker().read(still(0.0, 60) + ramp(0.0, 2.8, seconds) + still(2.8, 10))
            assertNotNull("$seconds s", seen)
            assertTrue("$seconds s: seen at ${seen!! - 60}", seen - 60 <= seconds)
        }
        t = 0
        assertNotNull("down", StairTracker().read(still(0.0, 60) + ramp(0.0, -2.8, 12)))
    }

    @Test
    fun aFlightSoonAfterAWalkIsSeen() {
        for (pause in listOf(4, 10, 18)) {
            t = 0
            val s = StairTracker()
            s.read(still(0.0, 60))
            s.startWalk(t * second)
            s.back(still(0.0, 20))
            s.endWalk()
            assertNotNull("$pause s", s.read(still(0.0, pause) + ramp(0.0, 2.8, 10) + still(2.8, 30)))
        }
    }

    @Test
    fun aSlowDriftIsNotAClimb() {
        assertNull(StairTracker().read(still(0.0, 60) + ramp(0.0, 4.0, 90) + still(4.0, 60)))
    }

    @Test
    fun aJumpOfASecondIsNotAClimb() {
        assertNull(StairTracker().read(still(0.0, 60) + listOf(-2.9) + still(0.1, 60)))
    }

    @Test
    fun puttingThePhoneDownIsBackAtTheHeight() {
        val s = StairTracker()
        assertNotNull(s.read(still(0.0, 60) + ramp(0.0, 2.0, 3) + still(2.0, 5)))
        s.endWalk()
        assertNull("still held up", s.back(still(1.3, 120)))
        assertNotNull("put down slowly", s.back(ramp(1.3, 0.2, 40) + still(0.2, 10)))
        assertFalse("said once", s.backAtHeight())
    }

    @Test
    fun aRealFlightIsNotBack() {
        val s = StairTracker()
        assertNotNull(s.read(still(0.0, 60) + ramp(0.0, 2.43, 10)))
        assertNull(s.back(still(2.43, 600)))
    }

    @Test
    fun theHeightIsForgottenAfterAWhile() {
        val s = StairTracker()
        assertNotNull(s.read(still(0.0, 60) + ramp(0.0, 2.0, 3) + still(2.0, 5)))
        assertNull(s.back(still(2.0, 15 * 60) + still(0.0, 60)))
    }

    @Test
    fun aSecondClimbKeepsTheFirstHeight() {
        val s = StairTracker()
        assertNotNull(s.read(still(0.0, 60) + ramp(0.0, 2.0, 3) + still(2.0, 5)))
        s.endWalk()
        s.add(++t * second, 999.7f)
        assertFalse(s.rememberHeight())
    }

    @Test
    fun theLogGetsTheLastMinute() {
        val s = StairTracker()
        s.read(still(0.0, 100))
        val m = s.lastMinute()
        assertEquals(61, m.size)
        assertEquals(60f, m.first().first, 0.01f)
        assertEquals(0f, m.last().first, 0.01f)
    }
}
