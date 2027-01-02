package com.enoch.arbitrator

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AppLogTest {
    @Test
    fun staysSmallAndKeepsTheNewest() {
        val file = File.createTempFile("log-phone", ".txt")
        try {
            AppLog.add(file, 1, "Tag", "one\ntwo\tthree")
            assertEquals("1\tWARN\tTag\tone two three\n", file.readText())

            for (i in 2L..1000L) AppLog.add(file, i, "Tag", "$i " + "x".repeat(900))
            assertTrue(file.length() < 34 * 1024)
            val lines = file.readLines()
            assertTrue(lines.last().startsWith("1000\tWARN\tTag\t1000 "))
            assertTrue(lines.all { it.split('\t').size == 4 })
        } finally {
            file.delete()
        }
    }
}
