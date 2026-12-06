local C=dofile('mods/cet/CyberpunkVRPort_Stereo/modules/computer_touch.lua')
local calls={};local sleeping=true;local blocked=false;local powered=true
inkWidgetRef={Get=function(w)return w end}
EComputerMenuType={MAIN=0};EDocumentType={MAIL=1}
GoToMenuEvent={new=function()return {} end}
local widget={IsInteractive=function()return true end}
local layout={screenSaverSlot=widget,HideWindow=function()calls.close=true end}
local owner={IsInSleepMode=function()return sleeping end,GetDevicePS=function()return {IsON=function()return powered end}end,
    QueueEvent=function(_,e)calls.event=e end}
local gc={IsA=function(_,name)return name=='ComputerInkGameController' end,
    GetOwnerEntity=function()return owner end,GetMainLayoutController=function()return layout end,
    IsInteractivityBlocked=function()return blocked end,GoToMenu=function(_,id)calls.menu=id end,
    OpenDocument=function(_,document)calls.document=document end}
local context=C.context(gc,widget)
local wake=C.sleepTarget(context)
assert(wake and C.usable(wake));assert(C.activate(wake))
assert(calls.event.wakeUp and calls.event.menuType==EComputerMenuType.MAIN)
blocked=true;calls.event=nil;assert(not C.activate(wake) and calls.event==nil)
blocked=false;powered=false;assert(not C.activate(wake));powered=true
local buttons={}
local menu={targetWidget=widget,IsA=function(_,n)return n=='ComputerMenuButtonController' end,GetMenuID=function()return 'mails' end}
assert(C.collect(context,widget,menu,'mail',buttons))
assert(not C.activate(buttons[1])) -- hidden menus behind the screen saver cannot run
sleeping=false;assert(C.sleepTarget(context)==nil and not C.activate(wake))
assert(C.activate(buttons[1]) and calls.menu=='mails')
local document={targetWidget=widget,IsA=function(_,n)return n=='ComputerDocumentThumbnailWidgetController' end}
C.collect(context,widget,document,'document',buttons)
assert(C.activate(buttons[2]) and calls.document==document) -- original controller owns reads/quest callbacks
assert(C.activate({computer=context,widget=widget,kind='computer_window_close'}) and calls.close)
local link={GetLinkAddress=function()return 'NETdir://test' end}
local page={CallCustomCallback=function(_,name)calls.callback=name end}
local browser={LoadWebPage=function(_,address)calls.home=address end}
assert(C.activate({computer=context,widget=widget,kind='computer_link',control=link,webPage=page,browser=browser}))
assert(page.lastClickedLinkAddress=='NETdir://test' and calls.callback=='OnLinkPressed' and calls.home==nil)
assert(C.activate({computer=context,widget=widget,kind='computer_link',control=link,browser=browser}))
assert(calls.home=='NETdir://test')
local bannerRoot={IsInteractive=function()return false end}
local bannerBtn={IsInteractive=function()return true end}
local bannerCtrl={bannerButtonWidget=bannerBtn,IsA=function(_,n)return n=='ComputerBannerWidgetController' end,GetBannerData=function()return 'banner-data' end}
layout.ShowFullBanner=function(_,gcArg,data)calls.banner={gc=gcArg,data=data} end
local bButtons={}
assert(C.collect(context,bannerRoot,bannerCtrl,'news/0',bButtons))
assert(bButtons[1].widget==bannerBtn and C.usable(bButtons[1]) and C.activate(bButtons[1]))
assert(calls.banner and calls.banner.data=='banner-data')
local tabTarget={IsInteractive=function()return true end}
local tabCtrl={targetWidget=tabTarget,IsA=function(_,n)return n=='ComputerMenuButtonController' end,GetMenuID=function()return 'devices' end}
local tabWidget={IsVisible=function()return true end,GetOpacity=function()return 1 end,GetController=function()return tabCtrl end}
layout.menuButtonList={IsA=function(_,n)return n=='inkCompoundWidget' end,GetNumChildren=function()return 1 end,GetWidgetByIndex=function(_,i)return i==0 and tabWidget or nil end}
C.addMenuButtons(context,bButtons)
C.addMenuButtons(context,bButtons) -- deduplicates
assert(#bButtons==2 and bButtons[2].widget==tabTarget and C.activate(bButtons[2]) and calls.menu=='devices')
print('PASS: computer wake ownership, blocked/asleep/off guards, native menu/document/banner callbacks, menuButtonList fallback and browser links')
