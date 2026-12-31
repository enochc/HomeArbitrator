package com.enoch.arbitrator

import org.junit.Assert.assertEquals
import org.junit.Test

class TripTest {
    private val min = 60_000L

    private fun Trip.by(now: Long) = arrival(now, carPicked = false).by

    @Test
    fun aRideStillCountsJustAfterItEnded() {
        val parked = Trip().started(Trip.DRIVING, min).started(Trip.WALKING, 20 * min)
        assertEquals("driving", Trip().started(Trip.DRIVING, min).by(50 * min))
        assertEquals("driving", parked.by(22 * min))
        assertEquals("walked on for a while", "walking", parked.by(30 * min))
    }

    @Test
    fun notSureIsNeverAGuess() {
        assertEquals(null, Trip().by(min))
        assertEquals(null, Trip().started(Trip.BIKING, min).ended(Trip.BIKING, 2 * min).by(10 * min))
        assertEquals(null, Trip().started(Trip.WALKING, min).ended(Trip.WALKING, 2 * min).by(3 * min))
    }

    @Test
    fun aBikeRideHomeAfterADriveIsABikeRide() {
        val t = Trip().started(Trip.DRIVING, min).ended(Trip.DRIVING, 5 * min).started(Trip.BIKING, 6 * min)
        assertEquals("biking", t.by(7 * min))
    }

    @Test
    fun yourOwnCarIsAYesOrNoOnlyWhenOneWasPicked() {
        val inCar = Trip().car(true, min)
        assertEquals(Arrival("driving", true), inCar.arrival(9 * min, carPicked = true))
        assertEquals(Arrival("driving", true), inCar.car(false, 9 * min).arrival(10 * min, carPicked = true))
        assertEquals(Arrival(null, false), inCar.car(false, 9 * min).arrival(20 * min, carPicked = true))
        assertEquals("dropped off", Arrival("driving", false), Trip().started(Trip.DRIVING, min).arrival(2 * min, carPicked = true))
        assertEquals(null, inCar.arrival(9 * min, carPicked = false).ownCar)
    }

    @Test
    fun aTripIsKeptUntilThePhoneRestarts() {
        val t = Trip().started(Trip.DRIVING, min).car(true, min).car(false, 2 * min)
        assertEquals(t, Trip.load(t.save(7), 7))
        assertEquals(Trip(), Trip.load(t.save(7), 8))
        assertEquals(Trip(), Trip.load(null, 7))
        assertEquals(Trip(), Trip.load("junk", 7))
    }

    @Test
    fun clearTravelResetsRideAndWalkingButKeepsCar() {
        val active = Trip().started(Trip.DRIVING, min).car(true, min)
        val cleared = active.clearTravel()
        assertEquals(null, cleared.ride)
        assertEquals(0L, cleared.rideEnded)
        assertEquals(false, cleared.walking)
        assertEquals(true, cleared.carConnected)
        assertEquals(null, cleared.by(60 * min))
    }
}
