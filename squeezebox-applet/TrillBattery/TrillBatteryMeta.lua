--[[
TrillBattery: tells Trill how much battery a Squeezebox Radio has left.
--]]

local oo            = require("loop.simple")

local AppletMeta    = require("jive.AppletMeta")
local System        = require("jive.System")

local appletManager = appletManager


module(...)
oo.class(_M, AppletMeta)


function jiveVersion(self)
	return 1, 1
end


function registerApplet(self)
end


-- Only the Radio ("baby") takes a battery.
function configureApplet(self)
	if System:getMachine() == "baby" then
		appletManager:loadApplet("TrillBattery")
	end
end
