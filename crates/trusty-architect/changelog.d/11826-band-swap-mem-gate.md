Fixed
- The builder band stops on swap activity (256 pages or more) only while memory free is unknown or under 20% (`BAND_SWAP_MEM_FREE_PCT`, owner ruling D0w), as `fleet-poll.py` does. Short swap bursts at 72-78% free no longer flap the band open -> stop -> open (#11826).
