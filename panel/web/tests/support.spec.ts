import { test, expect } from '@playwright/test'
test('support remains available without live state and requires review before sending', async ({ page }) => {
 await page.addInitScript(() => {
   let sends=0
   const calls:string[]=[]
   Object.assign(window,{supportCalls:calls,__HOPSENSE_PREVIEW__:{
     panel_view:()=>Promise.reject('Agent not running'),fit_height:()=>{},dismiss:()=>{calls.push('dismiss')},support_mode:()=>{},
     support_prepare:()=>({report:{id:'sr_'+'a'.repeat(32),description:'The app stopped',agent:{events:[],files:[{name:'live',status:'missing'}]}},destination:'https://sink.example',bytes:400}),
     support_save:()=>{calls.push('save');return {path:'/Downloads/hopsense-report-2026-09-28-1823.json.gz',name:'hopsense-report-2026-09-28-1823.json.gz',from:1790596380,to:1790599980,tz_offset_s:19800,headline:'No problem was measured on this connection in the window.',read_at:'https://hopsense.net/report'}},
     support_send:()=>{calls.push('send');if(++sends===1)return Promise.reject('Could not confirm delivery. Retry the same report.');return {id:'sr_'+'a'.repeat(32),expires_at:'2026-10-01T12:00:00Z'}}
   }})
 })
 await page.goto('/');await page.getByRole('button',{name:'Report a problem'}).click()
 await page.getByLabel('Describe the problem').fill('The app stopped');await page.getByRole('button',{name:'Prepare report',exact:true}).click()
 await expect(page.getByText('live: missing')).toBeVisible();await expect(page.getByRole('button',{name:'Send report'})).toBeDisabled()
 await page.keyboard.press('Escape');await expect(page.getByText('Review your report')).toBeVisible()
 await page.getByRole('button',{name:'Download report'}).click();await expect(page.getByRole('status')).toContainText('Saved locally')
 await expect(page.getByLabel('Message for your provider')).toHaveValue(/HopSense's summary: No problem was measured on this connection in the window\./)
 await page.getByLabel('I reviewed this report').check();await page.getByRole('button',{name:'Send report'}).click();await expect(page.getByRole('alert')).toContainText('Retry the same report')
 await page.getByRole('button',{name:'Send report'}).click();await expect(page.getByRole('status')).toContainText('Report received')
 expect(await page.evaluate(()=> (window as unknown as {supportCalls:string[]}).supportCalls)).toEqual(['save','send','send'])
 await page.screenshot({path:'test-results/support-receipt.png'})
})
// Save writes the report file (spec/report-v1.md): this report, the chosen
// window's measurements and the networks' public addresses. Send still sends
// the report alone, and the review says which carries what.
test('save to downloads writes the report file for the chosen window and says what each action carries', async ({ page }) => {
 await page.addInitScript(() => {
   const calls:unknown[]=[]
   Object.assign(window,{saveCalls:calls,__HOPSENSE_PREVIEW__:{
     panel_view:()=>Promise.reject('Agent not running'),fit_height:()=>{},support_mode:()=>{},
     support_prepare:(a:{hours:number,category:string})=>{calls.push(['prepare',a.hours,a.category]);return {report:{id:'sr_'+'b'.repeat(32),description:'Slow every evening',agent:{events:[],files:[]}},destination:null,bytes:300}},
     support_save:(a:{id:string})=>{calls.push(['save',a.id]);return {path:'/home/me/Downloads/hopsense-report-2026-09-28-1823.json.gz',name:'hopsense-report-2026-09-28-1823.json.gz',from:1790578380,to:1790599980,tz_offset_s:19800,headline:'No problem was measured on this connection in the window.',read_at:'https://hopsense.net/report'}},
     support_send:()=>{calls.push(['send']);return Promise.reject('not enrolled')}
   }})
 })
 await page.goto('/');await page.getByRole('button',{name:'Report a problem'}).click()
 await page.getByRole('radio',{name:'Last 6 hours'}).check();await page.getByRole('radio',{name:'App stopped or crashed'}).check()
 await page.getByLabel('Describe the problem').fill('Slow every evening');await page.getByRole('button',{name:'Prepare report',exact:true}).click()
 await expect(page.getByText('Send report sends this report')).toContainText('It excludes raw log messages, keys, network names, addresses')
 const save = page.getByText('Download report saves a file')
 await expect(save).toContainText('the networks used with their public addresses')
 await expect(save).toContainText('hopsense.net/report')
 await expect(page.getByText('This device has no assigned sink.')).toBeVisible()
 await expect(page.getByRole('button',{name:'Send report'})).toBeDisabled()
 await page.getByRole('button',{name:'Download report'}).click()
 await expect(page.getByRole('status')).toContainText('Saved locally: /home/me/Downloads/hopsense-report-2026-09-28-1823.json.gz')
 await expect(page.getByRole('button',{name:'Download report'})).toBeDisabled()
 expect(await page.evaluate(()=> (window as unknown as {saveCalls:unknown[]}).saveCalls)).toEqual([['prepare',6,'app'],['save','sr_'+'b'.repeat(32)]])
 await page.screenshot({path:'test-results/support-saved.png'})
})
test('support preparation can be cancelled while the collector is still running', async ({ page }) => {
 await page.addInitScript(() => {Object.assign(window,{__HOPSENSE_PREVIEW__:{panel_view:()=>Promise.reject('Agent not running'),fit_height:()=>{},support_mode:()=>{},support_prepare:()=>new Promise(()=>{})}})})
 await page.goto('/');await page.getByRole('button',{name:'Report a problem'}).click();await page.getByLabel('Describe the problem').fill('Cannot start the app');await page.getByRole('button',{name:'Prepare report',exact:true}).click()
 await expect(page.getByRole('status')).toContainText('Preparing');await page.getByRole('button',{name:'Back',exact:true}).click();await expect(page.getByRole('button',{name:'Report a problem'})).toBeVisible()
})
// The form's choices are drawn by the panel (2026-10-16): a <select> opened
// its list in the system's own menu, in the system's font and colours (GTK
// on Linux, AppKit on a Mac), which no stylesheet reaches. Radios underneath,
// so the keyboard still moves through them, and each label on one line.
test('the form draws its own choices and the keyboard moves through them', async ({ page }) => {
 await page.addInitScript(() => {Object.assign(window,{__HOPSENSE_PREVIEW__:{panel_view:()=>Promise.reject('Agent not running'),fit_height:()=>{},support_mode:()=>{}}})})
 await page.goto('/');await page.getByRole('button',{name:'Report a problem'}).click()
 await expect(page.locator('.support-editor select')).toHaveCount(0)
 const what=page.getByRole('radiogroup',{name:'What went wrong?'}),when=page.getByRole('radiogroup',{name:'When?'})
 await expect(what.getByRole('radio')).toHaveCount(5);await expect(when.getByRole('radio')).toHaveCount(3)
 await expect(what.getByRole('radio',{name:'Connection problem'})).toBeChecked();await expect(when.getByRole('radio',{name:'Last hour'})).toBeChecked()
 const heights=await page.locator('.choice-control span').evaluateAll(els=>els.map(e=>e.getBoundingClientRect().height))
 expect(new Set(heights).size).toBe(1)
 await when.getByRole('radio',{name:'Last hour'}).focus();await page.keyboard.press('ArrowRight')
 await expect(when.getByRole('radio',{name:'Last 6 hours'})).toBeChecked();await expect(when.getByRole('radio',{name:'Last 6 hours'})).toBeFocused()
 for (const scheme of ['dark','light'] as const) {await page.emulateMedia({colorScheme:scheme});await page.screenshot({path:`test-results/support-choices-${scheme}.png`})}
})
