--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Rojo Manager bridge for the Rojo Studio plugin (https://github.com/rojo-rbx/rojo).
--
-- patch_rojo_plugin.luau adds this module to the official Rojo plugin on the user's machine.
-- In Edit mode it polls Rojo Manager on a fixed local port without pause. Each poll reports the
-- place, the server Rojo is connected to, and Rojo's status, so Rojo Manager shows Connected only for
-- real sessions. An unpublished place (PlaceId 0) is named by its file name, which Studio gives
-- game.Name when it opens the file (see placeName). Rojo Manager holds the poll until it has a command for this Studio, or a few seconds.
--
-- The answer names the server of a running project with auto-connect linked to this place; the
-- bridge connects when that offer appears, accepting Rojo's initial sync prompt unless Rojo
-- Manager's settings say to ask. A command is one of the actions below; its result goes back with
-- the next poll. Commands only come from Rojo Manager, which takes them from agents through its
-- token-protected API.
-- While Rojo waits for its initial sync to be confirmed, the status carries a summary of what
-- accepting would do, so agents and the window see it before anyone accepts.
-- It also tells Rojo Manager how many Rojo plugins are running, so it can warn about a second one,
-- and how long this Studio has been idle. For a pull, it sends the instances the project syncs.
-- When a session starts, Rojo's reminder to connect is closed, and it stays away during the session.
--
-- In Edit mode and in a playtest's server it also sends Studio's Output to Rojo Manager in small
-- batches as lines appear, so agents can read prints, warnings, and errors. A playtest's client
-- cannot make HTTP requests, so its Output stays in Studio.
--
-- In a Studio Rojo Manager hides, Studio moves the user's cursor to the hidden game view when a
-- playtest's client starts with mouse lock on (first person, shift lock). So the playtest's server
-- asks Rojo Manager every few seconds whether its Studio is hidden (and the keep_cursor setting is
-- on), and while it is, flags each player and gives them an invisible modal button, which frees the
-- mouse. The client keeps that button, and undoes every mouse lock, because the button does nothing
-- while the right mouse button is down.
-- A client's plugins load after its camera script first locks the mouse. In a multiplayer playtest
-- the server's button is there before that. In a solo one the server's plugin is late too, so the
-- Edit-mode plugin slips a small script into Studio's copy of the place, which undoes locks until the
-- client's plugin takes over (see EARLY_UNLOCK).

local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")
local UserInputService = game:GetService("UserInputService")

local VERSION = 16
local POLL_URL = "http://localhost:34871/bridge/"
local REPORT_URL = "http://localhost:34871/rojo-plugins/"
local OUTPUT_URL = "http://localhost:34871/output"
local BACKUP_URL = "http://localhost:34871/backup"
local CAPTURE_URL = "http://localhost:34871/capture/"
local KEEP_CURSOR_URL = "http://localhost:34871/keep-cursor"
-- Set on each Player in a hidden Studio's playtest; the client then keeps a ScreenGui of this name
-- in PlayerGui. Both exist only while the playtest runs.
local KEEP_CURSOR_ATTRIBUTE = "RojoManagerKeepCursor"
-- How often a playtest's server asks whether its Studio is hidden, and how many unanswered asks in
-- a row (Rojo Manager closed) clear the flags.
local HIDDEN_RECHECK_SECONDS = 2
local HIDDEN_RECHECK_MISSES = 3
-- How many mouse locks a playtest's client undoes per frame. A game that locks again each time it is
-- undone would otherwise run into Roblox's event re-entrancy limit and fill the Output with errors.
local MAX_UNLOCKS_PER_FRAME = 4
-- The LocalScript a hidden Studio's solo playtest gets in ReplicatedFirst, which runs before the camera
-- script. It is in the edited place only while Studio copies it, and does nothing outside Studio.
local EARLY_UNLOCK_NAME = "RojoManagerEarlyUnlock"
local EARLY_UNLOCK_SECONDS = 5
local EARLY_UNLOCK = string.format(
	[[
local RunService = game:GetService("RunService")
if not RunService:IsStudio() then
	return
end
local UserInputService = game:GetService("UserInputService")
local unlocks = 0
local function unlock()
	if UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default and unlocks < %d then
		unlocks += 1
		UserInputService.MouseBehavior = Enum.MouseBehavior.Default
	end
end
UserInputService:GetPropertyChangedSignal("MouseBehavior"):Connect(unlock)
RunService.Heartbeat:Connect(function()
	unlocks = 0
	unlock()
end)
unlock()
]],
	MAX_UNLOCKS_PER_FRAME
)
-- The largest backup or capture Rojo Manager accepts, base64 included.
local MAX_BACKUP_BYTES = 64 * 1024 * 1024
-- Marks each copy in a backup with the full name it had, so restore finds its parent.
local BACKUP_PATH_ATTRIBUTE = "RojoManagerPath"
-- How long new Output lines wait to be sent together, and how many wait at most.
local OUTPUT_DELAY = 0.5
local MAX_OUTPUT_LINES = 500
-- Characters sent per line; Rojo Manager keeps no more.
local MAX_OUTPUT_TEXT = 2000
local OUTPUT_KINDS = {
	[Enum.MessageType.MessageOutput] = "output",
	[Enum.MessageType.MessageInfo] = "info",
	[Enum.MessageType.MessageWarning] = "warning",
	[Enum.MessageType.MessageError] = "error",
}
-- How long to wait before trying again when Rojo Manager does not answer.
local RETRY_SECONDS = 5
-- The largest poll Rojo Manager accepts, results included.
local MAX_POLL_BYTES = 1024 * 1024
-- Rojo's port when its port field is empty.
local DEFAULT_PORT = 34872
-- Paths a pending sync summary lists per kind of change.
local MAX_PENDING_PATHS = 20
-- How long connect with wait waits for Rojo to connect, ask to confirm, or fail.
local CONNECT_WAIT = 30
local SETTLED = { Connected = true, Confirming = true, Error = true }
-- How long ending a session waits for Rojo to finish starting it.
local START_WAIT = 10
-- Auto-connect sessions whose sync prompt is still to be accepted. A connect that waits does not
-- report such a prompt, which is gone a moment later.
local accepting = 0

-- Rojo renames the DataModel to the project's name on its first sync, and a playtest's copy of the
-- place is named "Game" without the DataModel's attributes. So the file name of a local place Rojo
-- Manager built ("MyGame-1a2b3c4d.rbxl") is kept in this attribute on ServerStorage, which goes into
-- the playtest server along with its attributes.
local PLACE_ATTRIBUTE = "RojoManagerPlace"

-- Remember a Rojo Manager local place's file name while game.Name still is it, which is right after
-- Studio opens the file. Places the user opened themselves are left untouched.
local function keepPlaceName()
	local built = string.match(game.Name, "%-%x%x%x%x%x%x%x%x%.rbxl$") ~= nil
	if game.PlaceId == 0 and built then
		game:GetService("ServerStorage"):SetAttribute(PLACE_ATTRIBUTE, game.Name)
	end
end

-- The name of an unpublished place, which Rojo Manager matches to a local place's file.
local function placeName(): string?
	if game.PlaceId ~= 0 then
		return nil
	end
	local kept = game:GetService("ServerStorage"):GetAttribute(PLACE_ATTRIBUTE)
	return if type(kept) == "string" then kept else game.Name
end

-- Whether to back up Studio-only instances before Rojo removes them: Rojo Manager's setting, from
-- its last poll answer.
local backupsEnabled = true

-- Whether a playtest started now should keep the user's cursor, from the last poll answer too.
local keepCursorNext = false

-- When something last happened in this Studio: a selection, an edit, or a sync from Rojo. Each
-- poll says how long ago, so Rojo Manager can close a Studio nobody uses. It counts Output itself.
local lastActivity = os.clock()
local function markActive()
	lastActivity = os.clock()
end

-- The instance at a full name from GetFullName ("Workspace.Map"), or nil. Names that contain dots
-- cannot be told apart from nesting, so those are not found.
local function findPath(path: string): Instance?
	local current: Instance = game
	for _, name in string.split(path, ".") do
		local child = current:FindFirstChild(name)
		if not child then
			return nil
		end
		current = child
	end
	return current
end

-- Send copies of instances Rojo is about to remove to Rojo Manager, which keeps them as a backup.
local function sendBackup(app, copies: { Instance }, paths: { string }, skipped: { string })
	local ok, data = pcall(function()
		local serialized = game:GetService("SerializationService"):SerializeInstancesAsync(copies)
		return buffer.tostring(game:GetService("EncodingService"):Base64Encode(serialized))
	end)
	for _, copy in copies do
		copy:Destroy()
	end
	local report = {
		placeId = game.PlaceId,
		placeName = placeName(),
		port = tonumber(app.port:getValue()) or DEFAULT_PORT,
		paths = paths,
		skipped = skipped,
		data = if ok then data else nil,
		error = if ok then nil else tostring(data),
	}
	if ok and #data > MAX_BACKUP_BYTES then
		report.data = nil
		report.error = `The copy is too large to send ({#data} bytes)`
	end
	local encoded, json = pcall(HttpService.JSONEncode, HttpService, report)
	if encoded then
		pcall(HttpService.RequestAsync, HttpService, {
			Url = BACKUP_URL,
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = json,
		})
	end
end

-- Before Rojo applies a patch, copy what it removes that exists only in Studio: instances Rojo does
-- not track, which arrive as Instances rather than ids. The instance map cannot tell them apart:
-- Rojo's own precommit hook runs first and gives them ids for its diff view (PatchTree.build).
-- Copying is instant; sending runs afterwards.
local function backUpRemovals(app, patch)
	if not backupsEnabled then
		return
	end
	local copies, paths, skipped = {}, {}, {}
	for _, removed in patch.removed do
		if typeof(removed) ~= "Instance" then
			continue
		end
		local path = removed:GetFullName()
		local ok, copy = pcall(removed.Clone, removed)
		if ok and copy then
			copy:SetAttribute(BACKUP_PATH_ATTRIBUTE, path)
			table.insert(copies, copy)
			table.insert(paths, path)
		else
			-- Terrain, or anything not Archivable.
			table.insert(skipped, path)
		end
	end
	if #paths > 0 or #skipped > 0 then
		task.spawn(sendBackup, app, copies, paths, skipped)
	end
end

-- The attached app's current poll loop, so a detached or reattached app's loop stops.
local attached: { [any]: {} } = {}
-- The attached app's Output connection.
local outputs: { [any]: RBXScriptConnection } = {}
-- The attached app's connections that mark activity.
local watching: { [any]: { RBXScriptConnection } } = {}

-- The session Rojo last started, from Bridge.session. Rojo sets its own serveSession only once
-- starting has returned, and starting shows a notification whose text it measures first. That
-- yields, for seconds while Studio is still loading, so a session can run without it.
local sessions: { [any]: any } = {}

-- Whether Rojo is in a session, or starting one.
local function inSession(app): boolean
	local session = sessions[app]
	return session ~= nil and session:getStatus() ~= "Disconnected"
end

-- Rojo's live session, if any.
local function connected(app): boolean
	local session = sessions[app]
	return session ~= nil and session:getStatus() == "Connected"
end

-- An instance's path as Rojo Manager shows it: "Workspace.Map", or "game" for the DataModel.
local function fullName(instance: Instance): string
	return if instance == game then "game" else instance:GetFullName()
end

local function count(changes, path: string?)
	changes.count += 1
	if path and #changes.paths < MAX_PENDING_PATHS then
		table.insert(changes.paths, path)
	end
end

-- Rojo 7.6 and later: the PatchTree Rojo builds for its diff view, walked as plain tables. Only the
-- top of an added subtree is listed; everything under it is counted.
local function summarizeTree(children, parentPath: string?, parentAdded: boolean, summary)
	for _, node in children do
		if type(node) ~= "table" then
			continue
		end
		local path = if typeof(node.instance) == "Instance"
			then fullName(node.instance)
			elseif parentPath and parentPath ~= "game" then `{parentPath}.{node.name}`
			else tostring(node.name)
		if node.patchType == "Add" then
			count(summary.added, if parentAdded then nil else path)
		elseif node.patchType == "Edit" then
			count(summary.changed, path)
		elseif node.patchType == "Remove" then
			count(summary.removed, path)
		end
		if type(node.children) == "table" then
			summarizeTree(node.children, path, node.patchType == "Add", summary)
		end
	end
end

-- Rojo 7.5 and earlier: the PatchSet itself, with the instance map it refers to.
local function summarizePatch(patch, instanceMap, summary)
	local function addedPath(id): string
		local added = patch.added[id]
		local parent = instanceMap.fromIds[added.Parent]
		local parentPath = if patch.added[added.Parent]
			then addedPath(added.Parent)
			elseif parent then fullName(parent)
			else nil
		return if parentPath and parentPath ~= "game" then `{parentPath}.{added.Name}` else tostring(added.Name)
	end
	for id, added in patch.added do
		count(summary.added, if patch.added[added.Parent] then nil else addedPath(id))
	end
	for _, change in patch.updated do
		local instance = instanceMap.fromIds[change.id]
		count(summary.changed, if instance then fullName(instance) else nil)
	end
	for _, removed in patch.removed do
		local instance = if typeof(removed) == "Instance" then removed else instanceMap.fromIds[removed]
		count(summary.removed, if instance then fullName(instance) else nil)
	end
end

-- The summary of the patch Rojo is waiting on, kept while that patch is the same.
local pendingCache: { source: any, summary: any }? = nil

-- What accepting Rojo's initial sync would do in Studio: instances added, changed, and removed, each
-- counted with its first paths. Rojo's initial diff only removes children of synced instances that
-- the project does not have, so every removal is an instance that exists only in Studio.
-- Rojo 7.5 and earlier keep that patch in confirmData and may still hold the last session's
-- patchTree; 7.6 and later build the patchTree when they ask.
-- nil when Rojo is not confirming, or its state has a shape this bridge does not know.
local function pendingSync(app)
	local state = app.state or {}
	local confirm = if type(state.confirmData) == "table" then state.confirmData else {}
	local tree = if confirm.patch == nil and type(state.patchTree) == "table" then state.patchTree else nil
	local source = confirm.patch or tree
	if state.appStatus ~= "Confirming" or type(source) ~= "table" then
		return nil
	end
	if pendingCache and pendingCache.source == source then
		return pendingCache.summary
	end
	local function changes()
		return { count = 0, paths = {} }
	end
	local summary = { removed = changes(), added = changes(), changed = changes() }
	local ok = pcall(function()
		if tree then
			summarizeTree(tree.ROOT.children, nil, false, summary)
		else
			summarizePatch(confirm.patch, confirm.instanceMap, summary)
		end
	end)
	if not ok then
		return nil
	end
	for _, kind in summary do
		table.sort(kind.paths)
	end
	pendingCache = { source = source, summary = summary }
	return summary
end

local function status(app)
	local state = app.state or {}
	-- appStatus is the page Rojo shows; its Settings page can sit over a session.
	local appStatus = state.appStatus
	if appStatus == "Settings" then
		appStatus = if connected(app) then "Connected" else "NotConnected"
	end
	return {
		bridge = VERSION,
		status = appStatus,
		host = app.host:getValue(),
		port = app.port:getValue(),
		projectName = state.projectName,
		address = state.address,
		-- Rojo keeps the last error message after reconnecting; only report a current one.
		error = if state.appStatus == "Error" then state.errorMessage else nil,
		pending = pendingSync(app),
	}
end

local function answer(app, choice: string)
	if (app.state or {}).appStatus ~= "Confirming" then
		error("Rojo is not waiting for a sync confirmation", 0)
	end
	app.confirmationBindable:Fire(choice)
	-- Answer with what came of it, not the prompt that was just answered. Rojo Manager waits 15 s.
	local deadline = os.clock() + 10
	while (app.state or {}).appStatus == "Confirming" and os.clock() < deadline do
		task.wait(0.1)
	end
	return status(app)
end

-- End the current session. Rojo ends only a session it has finished starting (see sessions), so
-- one that is still starting is waited for; stopping it sooner would let it connect afterwards.
-- A session waiting for its sync confirmation is aborted first, so its waiting thread does not
-- resume and apply its sync when a later session is accepted.
local function endSession(app)
	local deadline = os.clock() + START_WAIT
	while inSession(app) and app.serveSession ~= sessions[app] and os.clock() < deadline do
		task.wait(0.1)
	end
	if (app.state or {}).appStatus == "Confirming" then
		app.confirmationBindable:Fire("Abort")
	end
	local session = app.serveSession
	if session ~= nil then
		app:endSession()
		-- A stopped session's request to the server is still open, so a server stopped right after
		-- would fail it and put Rojo in Error. Nothing should hear from this session any more.
		session:onStatusChanged(function() end)
	end
	-- Also when Rojo never finished starting it, so it does not count as a session for good.
	sessions[app] = nil
end

-- A value as JSON can carry it; an Instance as its full name, and anything else as its text.
-- JSONEncode turns an Instance into null instead of failing, so plain values are picked by type.
local function encodable(value: any): any
	local kind = type(value)
	if kind == "nil" or kind == "boolean" or kind == "number" or kind == "string" then
		return value
	elseif kind == "table" and pcall(HttpService.JSONEncode, HttpService, value) then
		return value
	end
	return if typeof(value) == "Instance" then value:GetFullName() else tostring(value)
end

local actions = {
	status = status,
	-- Connect Rojo to the Rojo server on this computer at args.port. A session Rojo already has with
	-- that server is kept, such as the one auto-connect just started for the same place. With
	-- args.wait, return once Rojo connects, asks to confirm the initial sync, or fails, instead of
	-- at once.
	connect = function(app, args)
		local deadline = os.clock() + CONNECT_WAIT
		local port = tonumber(app.port:getValue()) or DEFAULT_PORT
		if not inSession(app) or port ~= args.port then
			endSession(app)
			-- A stale error would read as this attempt's outcome; clear it as Rojo's Okay button does.
			if (app.state or {}).appStatus == "Error" then
				app:setState({ appStatus = "NotConnected" })
			end
			app.setHost("localhost")
			app.setPort(tostring(args.port))
			-- Starting can yield on the sync lock, so it runs on its own thread.
			task.spawn(app.startSession, app)
		end
		while args.wait == true and (accepting > 0 or not SETTLED[status(app).status]) and os.clock() < deadline do
			task.wait(0.1)
		end
		return status(app)
	end,
	disconnect = function(app)
		endSession(app)
		return status(app)
	end,
	-- Send the instances a pull asks for to Rojo Manager. args.roots lists paths of names under the
	-- DataModel, each an instance the project syncs. A service cannot be serialized, so its
	-- children are sent instead. All of it is serialized at once, so references between the
	-- instances survive. Returns what was sent, in order, and the paths Studio does not have.
	capture = function(_app, args)
		local instances, entries, missing = {}, {}, {}
		for _, path in args.roots do
			local target: Instance? = game
			for _, name in path do
				target = target and target:FindFirstChild(name)
			end
			if not target or (target.Parent ~= game and not target.Archivable) then
				table.insert(missing, table.concat(path, "."))
			elseif target.Parent == game then
				local count = 0
				for _, child in target:GetChildren() do
					-- Serializing leaves these out, such as Rojo's session lock.
					if child.Archivable then
						table.insert(instances, child)
						count += 1
					end
				end
				table.insert(entries, { path = path, count = count, children = true })
			else
				table.insert(instances, target)
				table.insert(entries, { path = path, count = 1 })
			end
		end
		if #instances > 0 then
			local serialized = game:GetService("SerializationService"):SerializeInstancesAsync(instances)
			local data = buffer.tostring(game:GetService("EncodingService"):Base64Encode(serialized))
			if #data > MAX_BACKUP_BYTES then
				error(`The synced instances are too large to send ({#data} bytes)`, 0)
			end
			local response = HttpService:RequestAsync({
				Url = `{CAPTURE_URL}{args.id}`,
				Method = "POST",
				Headers = { ["Content-Type"] = "application/json" },
				Body = HttpService:JSONEncode({ data = data }),
			})
			if not response.Success then
				error(`Rojo Manager did not take the instances (HTTP {response.StatusCode})`, 0)
			end
		end
		return { entries = entries, missing = missing }
	end,
	accept = function(app)
		return answer(app, "Accept")
	end,
	abort = function(app)
		return answer(app, "Abort")
	end,
	-- Put a backup's copies (args.data, base64 .rbxm) back under their old parents, as one undoable
	-- step. Copies whose parent is gone are left out and listed as missing.
	restore = function(_app, args)
		local data = game:GetService("EncodingService"):Base64Decode(buffer.fromstring(args.data))
		local copies = game:GetService("SerializationService"):DeserializeInstancesAsync(data)
		local history = game:GetService("ChangeHistoryService")
		local recording = history:TryBeginRecording("Rojo Manager: Restore backup")
		local restored, missing = {}, {}
		for _, copy in copies do
			local path = copy:GetAttribute(BACKUP_PATH_ATTRIBUTE)
			copy:SetAttribute(BACKUP_PATH_ATTRIBUTE, nil)
			local parentPath = if type(path) == "string" then string.match(path, "^(.*)%.[^%.]+$") else nil
			local parent = if parentPath then findPath(parentPath) else nil
			if parent then
				copy.Parent = parent
				table.insert(restored, path)
			else
				copy:Destroy()
				table.insert(missing, if type(path) == "string" then path else copy.Name)
			end
		end
		if recording then
			history:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
		end
		return { restored = restored, missing = missing }
	end,
	-- Run args.code with plugin permissions. Returns what it printed and returned.
	luau = function(_app, args)
		local chunk, compileError = loadstring(args.code, "=execute_luau")
		if not chunk then
			error(compileError, 0)
		end
		local output = {}
		local function capture(prefix: string)
			return function(...)
				local parts = {}
				for index = 1, select("#", ...) do
					parts[index] = tostring((select(index, ...)))
				end
				table.insert(output, prefix .. table.concat(parts, " "))
			end
		end
		setfenv(chunk, setmetatable({ print = capture(""), warn = capture("warning: ") }, { __index = getfenv() }))
		local results = table.pack(pcall(chunk))
		if not results[1] then
			local printed = if #output > 0 then "\nOutput:\n" .. table.concat(output, "\n") else ""
			error(tostring(results[2]) .. printed, 0)
		end
		local returned = {}
		for index = 2, results.n do
			returned[index - 1] = encodable(results[index])
		end
		return {
			success = true,
			returnValue = if results.n <= 2 then returned[1] else returned,
			output = output,
		}
	end,
}

-- Run one command from Rojo Manager; the result travels with the next poll.
local function run(app, command)
	local handler = actions[command.action]
	if not handler then
		return { id = command.id, ok = false, value = `Unknown Rojo Manager bridge action: {command.action}` }
	end
	local ok, value = pcall(handler, app, command.args or {})
	return { id = command.id, ok = ok, value = if ok then value else tostring(value) }
end

-- The server Rojo has a live session with, or 0.
local function connectedPort(app): number
	if not connected(app) then
		return 0
	end
	return tonumber(app.port:getValue()) or DEFAULT_PORT
end

-- Answer the sync prompt of the session auto-connect just started, once Rojo asks.
local function acceptPrompt(app)
	accepting += 1
	local deadline = os.clock() + 30
	while os.clock() < deadline do
		local status = (app.state or {}).appStatus
		if status == "Confirming" then
			answer(app, "Accept")
			break
		elseif connected(app) or status == "Error" then
			break -- no prompt this time, or the connection failed
		end
		task.wait(0.2)
	end
	accepting -= 1
end

-- Poll until the plugin unloads. An auto-connect offer connects only when it appears (the place
-- opened, the server started, or auto-connect was turned on), so disconnecting by hand sticks.
local function poll(app, token: {})
	local id = Random.new():NextInteger(1, 2 ^ 31 - 1)
	local offered: number? = nil
	local result = nil
	while attached[app] == token do
		local started = os.clock()
		local report = {
			placeId = game.PlaceId,
			placeName = placeName(),
			port = connectedPort(app),
			rojo = status(app),
			result = result,
			idle = math.floor(os.clock() - lastActivity),
			keepCursor = keepCursorNext,
		}
		local encoded, json = pcall(HttpService.JSONEncode, HttpService, report)
		if result and (not encoded or #json > MAX_POLL_BYTES) then
			local problem = if encoded
				then `The result is too large to send ({#json} bytes). Return less.`
				else `The result could not be sent: {json}`
			report.result = { id = result.id, ok = false, value = problem }
			json = HttpService:JSONEncode(report)
		end
		local ok, response = pcall(HttpService.RequestAsync, HttpService, {
			Url = `{POLL_URL}{id}`,
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = json,
		})
		result = nil
		local body = nil
		if ok and response.Success then
			local decoded, value = pcall(HttpService.JSONDecode, HttpService, response.Body)
			body = if decoded and type(value) == "table" then value else nil
		end
		local offer: number? = if body and type(body.port) == "number" then body.port else nil
		-- No session, whatever page Rojo shows (Error after a lost connection, or Settings).
		if offer ~= nil and offer ~= offered and not inSession(app) then
			actions.connect(app, { port = offer })
			if body and body.accept == true then
				task.spawn(acceptPrompt, app)
			end
		end
		offered = offer
		if body and type(body.backups) == "boolean" then
			backupsEnabled = body.backups
		end
		local keep = body ~= nil and body.keepCursor == true
		local keepChanged = keep ~= keepCursorNext
		keepCursorNext = keep
		if body and type(body.command) == "table" then
			result = run(app, body.command)
		elseif os.clock() - started < 1 and not keepChanged then
			-- Rojo Manager is not running, or did not hold the poll. It answers at once when keepCursor
			-- changes.
			task.wait(RETRY_SECONDS)
		end
	end
end

-- Close Rojo's reminders to connect, the notifications with a Connect button. Rojo closes its
-- reminder when a session starts, but only one its state already holds: while a render of Rojo's
-- waits on a text measurement, new notifications are held back, and a reminder among them stayed
-- up for the whole session. A state update given as a function sees those too.
local function closeReminders(app)
	app:setState(function(state)
		if type(state.notifications) ~= "table" then
			return nil
		end
		local notifications = table.clone(state.notifications)
		local closed = false
		for id, notification in notifications do
			if type(notification.actions) == "table" and notification.actions.Connect then
				notifications[id] = nil
				closed = true
			end
		end
		return if closed then { notifications = notifications } else nil
	end)
	app.dismissSyncReminder = nil
end

-- Rojo 7.6 and later look for a serving server every 30 seconds and remind the user to connect.
-- A session can start while that check runs, or while Rojo does not know of it yet (see
-- sessions), so the reminder is skipped during a session, and closed when a session started
-- while it was being shown.
local function skipRemindersWhileSyncing(app)
	local send = app.sendSyncReminder
	if type(send) ~= "function" then
		return
	end
	app.sendSyncReminder = function(self, ...)
		if inSession(self) then
			return
		end
		send(self, ...)
		if inSession(self) then
			closeReminders(self)
		end
	end
end

-- Each running Rojo plugin opens one "Rojo <version>" widget.
local function countRojoPlugins(): number
	local count = 0
	for _, gui in game:GetService("PluginGuiService"):GetChildren() do
		if gui:IsA("DockWidgetPluginGui") and string.match(gui.Name, "^Rojo %d") then
			count += 1
		end
	end
	return count
end

local function reportRojoPlugins()
	-- Other plugins finish loading after this one; give them time to open their widgets.
	task.wait(5)
	pcall(HttpService.RequestAsync, HttpService, {
		Url = REPORT_URL .. countRojoPlugins(),
		Method = "GET",
	})
end

-- Send this DataModel's Output to Rojo Manager: what it logged before the plugin loaded, then each
-- new line, batched for OUTPUT_DELAY. Nothing is sent while the Output is quiet.
local function forwardOutput(app, context: string)
	local pending = {}
	local scheduled = false
	local function send()
		scheduled = false
		local lines = pending
		pending = {}
		local ok, json = pcall(HttpService.JSONEncode, HttpService, {
			placeId = game.PlaceId,
			placeName = placeName(),
			context = context,
			lines = lines,
		})
		if ok then
			pcall(HttpService.RequestAsync, HttpService, {
				Url = OUTPUT_URL,
				Method = "POST",
				Headers = { ["Content-Type"] = "application/json" },
				Body = json,
			})
		end
	end
	local function add(text: string, messageType: Enum.MessageType)
		if #pending >= MAX_OUTPUT_LINES then
			table.remove(pending, 1)
		end
		-- Cut at a character boundary: half a UTF-8 character would make the whole batch fail to encode.
		local cut = utf8.offset(text, MAX_OUTPUT_TEXT + 1)
		if cut then
			text = string.sub(text, 1, cut - 1)
		end
		table.insert(pending, { text = text, kind = OUTPUT_KINDS[messageType] or "output" })
		if not scheduled then
			scheduled = true
			task.delay(OUTPUT_DELAY, send)
		end
	end
	add(`{context} started`, Enum.MessageType.MessageInfo)
	-- Only as much history as fits beside that first line.
	local history = LogService:GetLogHistory()
	for index = math.max(1, #history - MAX_OUTPUT_LINES + 2), #history do
		add(history[index].message, history[index].messageType)
	end
	outputs[app] = LogService.MessageOut:Connect(add)
end

-- Whether Rojo Manager says to keep the user's cursor: this Studio's window is hidden and its
-- keep_cursor setting is on. nil when it does not answer.
local function keepCursor(): boolean?
	local ok, response = pcall(HttpService.RequestAsync, HttpService, { Url = KEEP_CURSOR_URL, Method = "GET" })
	if not ok or not response.Success then
		return nil
	end
	local decoded, answer = pcall(HttpService.JSONDecode, HttpService, response.Body)
	return decoded and type(answer) == "table" and answer.keep == true
end

-- An invisible modal button: while it is in PlayerGui and enabled, Roblox keeps the mouse free.
local function modalGui(): ScreenGui
	local button = Instance.new("TextButton")
	button.Size = UDim2.fromOffset(0, 0)
	button.BackgroundTransparency = 1
	button.Text = ""
	button.AutoButtonColor = false
	button.Selectable = false
	button.Modal = true
	local screen = Instance.new("ScreenGui")
	screen.Name = KEEP_CURSOR_ATTRIBUTE
	screen.ResetOnSpawn = false
	button.Parent = screen
	return screen
end

-- In a playtest's server, for as long as it runs: while Rojo Manager says to keep the cursor, flag
-- each player, as when an agent hides the Studio mid-playtest. Once the window is shown, the setting
-- is off, or Rojo Manager is gone, the flags go, or turn false in a playtest with the early unlock
-- script, whose client keeps the mouse free until it is told. The button is there before the flag, so
-- the client adopts it.
local function keepCursorWhileHidden()
	local players = game:GetService("Players")
	local early = game:GetService("ReplicatedFirst"):FindFirstChild(EARLY_UNLOCK_NAME) ~= nil
	local keeping: boolean?, misses = nil, 0
	local function flag(player: Player)
		local playerGui = player:FindFirstChildOfClass("PlayerGui")
		local screen = playerGui and playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE)
		if keeping and playerGui and not screen then
			modalGui().Parent = playerGui
		end
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, if early then keeping else keeping or nil)
		if not keeping and screen then
			screen:Destroy()
		end
	end
	players.PlayerAdded:Connect(flag)
	while true do
		local answer = keepCursor()
		misses = if answer == nil then misses + 1 else 0
		local keep = if answer ~= nil then answer elseif misses < HIDDEN_RECHECK_MISSES then keeping else false
		if keep ~= keeping then
			keeping = keep
			for _, player in players:GetPlayers() do
				flag(player)
			end
		end
		task.wait(HIDDEN_RECHECK_SECONDS)
	end
end

-- In a playtest's client: while the local player is flagged, keep the modal button in PlayerGui and
-- undo every mouse lock, so Studio leaves the user's cursor alone. The game's own UI code may clear
-- PlayerGui or turn its ScreenGuis off, so a removed button is made again and a disabled one enabled.
local function freeMouseWhileFlagged()
	local players = game:GetService("Players")
	-- The signal's Wait gives no value, so LocalPlayer is read again after it.
	while not players.LocalPlayer do
		players:GetPropertyChangedSignal("LocalPlayer"):Wait()
	end
	local player = players.LocalPlayer :: Player
	local playerGui = player:WaitForChild("PlayerGui")
	local early = game:GetService("ReplicatedFirst"):FindFirstChild(EARLY_UNLOCK_NAME)
	-- Unflagged means no, except until the server's first answer in a playtest that started unlocked.
	local function keeps(): boolean
		local flag = player:GetAttribute(KEEP_CURSOR_ATTRIBUTE)
		return flag == true or flag == nil and early ~= nil
	end
	local gui: ScreenGui? = nil
	-- On the change itself: a lock set as the right button goes down moves the cursor before the next
	-- frame. The modal button still covers a game that locks again past the cap.
	local unlocks = 0
	local function unlock()
		if
			keeps()
			and UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default
			and unlocks < MAX_UNLOCKS_PER_FRAME
		then
			unlocks += 1
			UserInputService.MouseBehavior = Enum.MouseBehavior.Default
		end
	end
	UserInputService:GetPropertyChangedSignal("MouseBehavior"):Connect(unlock)
	-- A lock left past the cap changes nothing more, so it is undone here.
	RunService.Heartbeat:Connect(function()
		unlocks = 0
		unlock()
	end)
	local function update()
		-- Not while the playtest ends and takes PlayerGui with it.
		if not playerGui:IsDescendantOf(game) then
			return
		end
		unlock()
		local keep = keeps()
		if keep and not gui then
			local screen = (playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE) or modalGui()) :: ScreenGui
			gui = screen
			screen.Enabled = true
			screen:GetPropertyChangedSignal("Enabled"):Connect(function()
				screen.Enabled = true
			end)
			screen.AncestryChanged:Connect(function()
				if gui == screen and screen.Parent ~= playerGui then
					gui = nil
					-- Moved elsewhere by the game: made again, so this one goes.
					task.defer(function()
						screen:Destroy()
						update()
					end)
				end
			end)
			screen.Parent = playerGui
		elseif not keep then
			local screen = gui or playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE)
			gui = nil
			if screen then
				screen:Destroy()
			end
		end
	end
	player:GetAttributeChangedSignal(KEEP_CURSOR_ATTRIBUTE):Connect(update)
	update()
	-- Taken over from here on.
	if early then
		early:Destroy()
	end
end

-- In Edit mode: as a solo playtest starts in a hidden Studio, put the early unlock script in the place
-- just long enough for Studio to copy it. EditModeActive turns false before Studio makes that copy, and
-- stays true for a multiplayer playtest.
local function unlockPlaytestsEarly(app)
	local replicatedFirst = game:GetService("ReplicatedFirst")
	local testService = game:GetService("StudioTestService")
	local function remove()
		local left = replicatedFirst:FindFirstChild(EARLY_UNLOCK_NAME)
		if left then
			left:Destroy()
		end
	end
	remove() -- from a Studio that crashed as a playtest started
	local changed = testService:GetPropertyChangedSignal("EditModeActive"):Connect(function()
		remove()
		if testService.EditModeActive or not keepCursorNext then
			return
		end
		local early = Instance.new("LocalScript")
		early.Name = EARLY_UNLOCK_NAME
		early.Source = EARLY_UNLOCK
		early.Parent = replicatedFirst
		task.delay(EARLY_UNLOCK_SECONDS, early.Destroy, early)
	end)
	table.insert(watching[app], changed)
end

local Bridge = {}

-- Called from App:init. Only the Edit-mode plugin is controllable; it and a playtest's server
-- forward Output. In a hidden Studio, a playtest also keeps the user's cursor where it is.
function Bridge.attach(app)
	if not RunService:IsEdit() then
		if RunService:IsServer() then
			task.spawn(keepCursorWhileHidden)
			forwardOutput(app, "server")
		else
			task.spawn(freeMouseWhileFlagged)
		end
		return
	end
	keepPlaceName()
	skipRemindersWhileSyncing(app)
	forwardOutput(app, "edit")
	local history = game:GetService("ChangeHistoryService")
	watching[app] = {
		game:GetService("Selection").SelectionChanged:Connect(markActive),
		history.OnRecordingFinished:Connect(markActive),
		history.OnUndo:Connect(markActive),
		history.OnRedo:Connect(markActive),
	}
	local token = {}
	attached[app] = token
	-- Deferred until App:init has finished, so the host and port the poll reports are set.
	task.defer(poll, app, token)
	task.spawn(reportRojoPlugins)
	task.spawn(unlockPlaytestsEarly, app)
end

-- Called from App:startSession just before a session starts, so even its first sync is covered.
function Bridge.session(app, serveSession)
	sessions[app] = serveSession
	closeReminders(app)
	serveSession:hookPrecommit(function(patch)
		markActive()
		backUpRemovals(app, patch)
	end)
end

-- Called from App:willUnmount when the plugin unloads.
function Bridge.detach(app)
	attached[app] = nil
	sessions[app] = nil
	if outputs[app] then
		outputs[app]:Disconnect()
		outputs[app] = nil
	end
	for _, connection in watching[app] or {} do
		connection:Disconnect()
	end
	watching[app] = nil
end

return Bridge
