--[[
TrillBattery: tells Trill how much battery a Squeezebox Radio has left.

Reads the battery once a minute and sends the server this Radio is connected
to `battery percent:N charging:0|1`, on each change and at least every five
minutes. It shows nothing, and says nothing when it can't read or send.
--]]

local math, pcall, tonumber = math, pcall, tonumber

local io        = require("io")
local oo        = require("loop.simple")

local Applet    = require("jive.Applet")
local Player    = require("jive.slim.Player")
local Framework = require("jive.ui.Framework")
local Timer     = require("jive.ui.Timer")


module(...)
oo.class(_M, Applet)


local SYSFS        = "/sys/devices/platform/i2c-adapter:i2c-1/1-0010/"
local READ_EVERY   = 60 * 1000
-- A little under five minutes, so that the fifth reading always sends.
local REPEAT_AFTER = 290 * 1000

-- charger_state, as SqueezeboxBabyApplet reads it
local NO_BATTERY   = 1
local FULL         = 2
local ON_BATTERY   = 3
local VERY_LOW     = 35


local function _read(name)
	local fh = io.open(SYSFS .. name, "r")
	if not fh then
		return nil
	end
	local text = fh:read("*a")
	fh:close()
	return text and tonumber(text)
end


-- Percent left and whether it's on mains, or nil if there's nothing to say.
local function _battery()
	local state = _read("charger_state")
	if not state or state == NO_BATTERY then
		return nil
	end

	local charging
	if state == ON_BATTERY or state == VERY_LOW then
		charging = 0
	elseif state == FULL or math.floor(state / 8) % 2 == 1 then
		charging = 1
	else
		return nil
	end

	local charge, capacity = _read("battery_charge"), _read("battery_capacity")
	if not charge or not capacity or capacity <= 0 then
		return nil
	end
	local percent = math.floor(charge / capacity * 100 + 0.5)
	return math.max(0, math.min(100, percent)), charging
end


local function _report(self)
	local percent, charging = _battery()
	if not percent then
		return
	end

	-- Asking a disconnected server would make the Radio reconnect to it.
	local player = Player:getLocalPlayer()
	if not player or not player:isConnected() then
		return
	end

	local server, now = player:getSlimServer(), Framework:getTicks()
	if server == self.server and percent == self.percent and charging == self.charging
		and now >= self.sentAt and now - self.sentAt < REPEAT_AFTER then
		return
	end

	player:send({ "battery", "percent:" .. percent, "charging:" .. charging }, true)
	self.server, self.percent, self.charging, self.sentAt = server, percent, charging, now
end


function init(self)
	self.timer = Timer(READ_EVERY, function() pcall(_report, self) end)
	self.timer:start()
end


-- Stay loaded: the timer belongs to this applet.
function free(self)
	return false
end
