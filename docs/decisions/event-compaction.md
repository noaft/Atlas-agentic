# Thiết kế compact theo event cho Atlas

**Trạng thái:** Đây là thiết kế đã duyệt ngày 28/11/2026, được giữ làm tài liệu
lịch sử. Hợp đồng triển khai hiện hành mô tả Target, record, Keep/Drop/Join và
các giới hạn trong [conversation](../contracts/conversations.md#building-model-input), schema
checkpoint trong [session](../contracts/sessions.md), và cấu hình trong [User
Settings](../contracts/desktop-state.md#compaction-settings). Các mặc định, cấu trúc summary
và fan-in của bản thiết kế cũ chỉ áp dụng cho bối cảnh của tài liệu này. Kiểm
thử với provider giả kiểm tra việc giữ bằng chứng trong request kế tiếp.
Benchmark chất lượng, chi phí và độ trễ với model production được hoãn.

Đối chiếu với hợp đồng hiện hành: [session](../contracts/sessions.md), [context hội thoại](../contracts/conversations.md), [live input](../contracts/live-chat-input.md), [wakeup](../contracts/wakeup.md), [provider](../contracts/model-providers.md), [delegation](../contracts/delegated-agents.md). Thiết kế này được duyệt theo yêu cầu “Xong rồi triển khai đi bro”; trạng thái thực hiện được ghi riêng trong các hợp đồng hiện hành.

## 1. Những điểm đã thống nhất và những điểm đang đề xuất

Người dùng đã đồng ý với hướng:

- Compact dựa trên event, bao gồm diễn biến và kết quả của tool.
- Dùng bản tóm tắt có cấu trúc, cập nhật dần.
- Có thể gom ba bản tóm tắt thành một bản cấp cao hơn.
- Bảo vệ công việc đang chạy/chờ xử lý; phần đã xử lý xong trong cùng turn vẫn có thể compact.
- Session gốc vẫn là nguồn dữ liệu duy nhất cho chat.

Bản này cụ thể hóa hướng đã được duyệt. Các ngưỡng token, số lượt gần đây và ngân sách là default có thể cấu hình; chưa được tối ưu bằng benchmark trên model production.

**Ý nghĩa của “compact”:** thay một phần context gửi model bằng thông tin gọn hơn. Không xóa event gốc, không thu nhỏ lịch sử hiển thị, không khởi động lại công việc và không thực thi lại tool.

## 2. Vấn đề cần giải quyết

Context hiện tại gồm lịch sử từ session và continuation của turn đang chạy. Cả hai có thể lớn:

1. Nhiều turn trước tích lũy yêu cầu, trả lời và bằng chứng tool.
2. Một turn duy nhất có thể gọi hàng trăm tool.
3. Output đọc file, tìm kiếm, test và shell có thể chiếm phần lớn token.
4. Retry và các lần đọc kết quả có thể đưa nhiều thông tin gần giống nhau vào context.
5. Tóm tắt quá mạnh có thể làm mất lỗi gốc, yêu cầu sửa đổi của người dùng hoặc dấu vết một hành động đã thực hiện.

Vì vậy, compact chỉ ở ranh giới giữa các turn là chưa đủ. Chỉ tóm tắt lịch sử cũ cũng chưa đủ nếu `tool_results` trong continuation vẫn tiếp tục phình ra.

Mục tiêu tối ưu là **chi phí và khả năng hoàn thành cả công việc**, gồm cả số lần phải đọc lại bằng chứng và số hành động bị lặp. Không chỉ đo tỷ lệ giảm token của một request.

## 3. Các cách đã cân nhắc

| Cách | Điểm mạnh | Đánh đổi | Vai trò đề xuất |
| --- | --- | --- | --- |
| Che output tool cũ bằng quy tắc | Rẻ, xác định được bằng code, giữ nguyên câu chữ khác | Không giải quyết hết tăng trưởng hội thoại; cần khả năng đọc lại | Hỗ trợ giảm dữ liệu lặp và output đã xử lý |
| Tóm tắt có cấu trúc theo event, cập nhật dần, gộp ba node | Giữ trạng thái công việc, dùng được qua nhiều provider, có truy vết | Tốn request tóm tắt; có mất mát thông tin | **Cơ chế chính trong thiết kế này** |
| Compact native của provider | Provider xử lý một phần vòng đời và có thể giữ trạng thái riêng | Định dạng/khả năng phụ thuộc provider; có loại nội dung opaque | Có thể thêm sau dưới `ModelProvider`, không làm nguồn state chung ban đầu |

Hướng thứ hai phù hợp với quyết định đã trao đổi. Kết hợp quy tắc giảm phần thừa của hướng một, nhưng giữ việc tóm tắt có cấu trúc làm trung tâm.

Không bổ sung vector database, embedding search hoặc một thư mục memory mới trong phiên bản đầu.

## 4. Các bất biến

1. Mỗi chat vẫn có một file session. Summary và checkpoint nằm trong file đó; không tái tạo `memory/`, `activities/` hay conversation sidecar.
2. Event gốc không bị sửa/xóa khi compact. View chat tiếp tục được dựng từ bản gốc.
3. Compact không cấp quyền, không thay workspace, không thay tool registry, không xác nhận approval và không chạy tool nghiệp vụ.
4. Không suy luận “chưa chạy” từ việc thiếu kết quả. Hành động đã bắt đầu mà chưa có kết quả có trạng thái **unknown**.
5. Một kết quả lỗi không được biến thành thành công trong summary. Việc model nói “đã xong” không tương đương bằng chứng runtime.
6. Chỉ công bố checkpoint sau khi kiểm tra nguồn, cấu trúc, phạm vi bao phủ, các tham chiếu và ngân sách.
7. Khi compact lỗi hoặc bị hủy, tiếp tục giữ checkpoint đã công bố gần nhất và toàn bộ dữ liệu chưa compact.
8. Không gửi nội dung compact vào diagnostics; chỉ ghi ID, token, thời gian và trạng thái an toàn.
9. Screenshots, image bytes và reasoning text riêng tư không trở thành dữ liệu checkpoint. Chỉ dùng nội dung văn bản được phép lưu theo hợp đồng session hiện tại.
10. Stop, final, đóng owner và restart không được kích hoạt thêm inference ngầm. Lần gửi tiếp theo là một hành động mới được người dùng cho phép.
11. Giới hạn model chưa biết thì vẫn là chưa biết. Không suy ra context window từ tên model.

## 5. Đơn vị xử lý: event, work unit và pin

### 5.1 Event là dữ liệu nguồn

Dùng `sequence` của session làm định danh nguồn, kết hợp `sessionId` và khi cần `agentRunId`. Không dùng vị trí trong mảng history đã render, vì một event có thể sinh nhiều phần context hoặc không sinh phần nào.

Các event metadata như thời gian, usage, `context_prepared` và event compact không tự trở thành nội dung gửi LLM. Digest nguồn được tính theo policy projection được gắn phiên bản.

**Đơn vị coverage nhỏ nhất là `ContextItem`, không nhất thiết là nguyên event.** Native projection tạo `itemId` từ `(eventSequence, partKey, projectionPolicyVersion)`. `partKey` là một vị trí ổn định như `/data/activity/records/4` hoặc một trường outcome/output được đặt tên; không phải offset token và không do model đặt. Một event có thể sinh item cho outcome và item riêng cho output, để giữ outcome/error pin nhưng tóm tắt output đã xử lý.

Mỗi item có nguồn, nội dung chuẩn hóa và logical order key. Logical order do projection hiện hành xác định, gồm cả vị trí chèn overlay/record của legacy; không mặc định sort theo sequence vật lý khi dữ liệu cũ đã có overlay. `sourceRanges` giúp truy xuất/hash event gốc; `sourceItemIds` mới là tập coverage dùng để chống lặp. Hai node có thể cùng tham chiếu một event nhưng phải thay thế các item khác nhau của nó. Raw item và summary item cùng xuất hiện chỉ khi coverage của chúng disjoint.

Frontier sắp theo logical order của item. Node chỉ thay một dải item logic liên tiếp; user steering/pin ở giữa chia dải thành các vùng riêng. Work unit kéo qua steering được xét eligibility chung nhưng chia thành các placement fragment ở hai phía, giữ cùng work-unit ID; không mang một kết quả qua phía bên kia lời sửa đổi của người dùng.

### 5.2 Work unit là nhóm sự kiện có quan hệ

Không gom đủ N event bất kỳ rồi cắt. Xác định các nhóm:

- Yêu cầu tool → approval/denial → start → kết quả hoặc trạng thái unknown.
- Kết quả được chọn qua `read_execution` → lần inference thực sự nhận phần đó.
- Một model attempt và output được chấp nhận, thất bại hoặc superseded.
- User input và các supplemental input theo đúng thứ tự native đã nhận.
- Child run với parent/run ID và báo cáo/kết quả riêng.

Một work unit có thể chứa event không kề nhau khi nhiều tool chạy song song. Native runtime xác định quan hệ bằng ID và revision; summarizer không tự ghép theo tên tool.

### 5.3 Pin là dữ liệu phải còn nguyên trong context hiện tại

Pin không nhất thiết là toàn bộ event lớn. Đó là phần biểu diễn nguyên văn được chọn và các trường trạng thái cần thiết để tiếp tục an toàn.

| Dữ liệu | Trạng thái xử lý |
| --- | --- |
| Tool/child đang chạy, cancelling hoặc chờ approval | Pin yêu cầu, ID, trạng thái và thông tin điều khiển hiện tại |
| Kết quả vừa đến, model chưa nhận/được chấp nhận là đã nhận | Pin outcome và phần output đã chọn |
| Wakeup batch chưa xử lý/ack | Pin batch ID, revision, trạng thái giao nhận; không compact để bỏ qua ack |
| Tool bắt đầu nhưng mất kết quả sau crash | Pin trạng thái unknown và tham chiếu; không coi như chưa thực hiện |
| Tin nhắn mới, supplemental input chưa áp dụng, steering đang chờ | Giữ nguyên; chưa đưa vào summary nguồn |
| Câu trả lời đang stream | Giữ trong buffer hiện tại; không compact delta |
| Protocol repair/retry đang dùng một request snapshot | Giữ nguyên snapshot cho tới hết lần thử đó |
| Lỗi chưa giải quyết | Giữ một bản lỗi chính xác, có nguồn và trạng thái; bằng chứng dài đã được xử lý có thể tóm tắt |
| Các lượt trao đổi gần nhất trong phần tail bảo vệ | Giữ nguyên theo ranh giới trao đổi/work unit |

**Phân biệt quan trọng:** output tool cũ liên quan tới một lỗi chưa giải quyết có thể được tóm tắt, nhưng mã lỗi/chi tiết cần thiết và trạng thái unresolved vẫn nằm trong pin. Không có cách chứng minh phần nào đủ cần thiết thì giữ nguyên, chấp nhận báo thiếu ngân sách thay vì cắt tùy tiện.

### 5.4 Khi nào kết quả đã được model xử lý?

Không dựa vào việc tool đã terminal hoặc wakeup đã được giao.

Runtime ghi nhận một `context_observed` khi:

1. Một model request thực sự chứa outcome/output revision đó trong context.
2. Request trả về phản hồi hợp lệ, vượt qua validation và không bị Stop/steering làm superseded.
3. Runtime chấp nhận phản hồi và ghi nhận các source reference đã có trong snapshot.

Đây là bằng chứng **đã đưa kết quả vào một lần inference được chấp nhận**, không phải bằng chứng model hiểu đúng hay công việc đã thành công.

Các kết quả hiện chỉ có metadata notification mà chưa được model đọc qua tool vẫn được giữ dưới dạng chưa xử lý; output đầy đủ không bị ép nhét vào prompt chỉ để đánh dấu observed.

V3 phải chuẩn hóa bằng chứng trước khi tạo request: selected output được redact/giới hạn theo policy thành một canonical `ContextItem`, và executor lẫn summarizer đều dùng bản đó. Payload canonical nằm trong field output của `tool_result`, hoặc event `context_evidence` cho một selected page; checkpoint chỉ dẫn lại, không chép thêm body. UI tự tạo view details ngắn hơn nếu cần, không dùng UI details 8 KiB làm nguồn đại diện cho một page 16 KiB mà executor đã thấy.

Một `PreparedContextSnapshot` ghi manifest gồm `itemId`, event/field nguồn, execution ID + revision nếu có, byte range/cursor, truncation/omission mode và SHA-256 của **phần thực sự có trong payload đã render**. Nếu continuation chỉ có marker bỏ output, receipt chỉ xác nhận marker; không đánh dấu output gốc đã observed. Không thể tạo canonical source đầy đủ/bền vững vì storage/quota thì không nhận output đó là một item đã an toàn để compact; không cho checkpoint tự bịa lại phần bị thiếu. Với nội dung live khác bản journal đã sanitize, manifest lưu digest/selection của live representation và tham chiếu bản journal, không lưu raw secret/image để cố làm hai bản giống nhau.

`context_observed` chỉ ghi receipt của những item trong manifest của request được chấp nhận. Nội dung bí mật đã redacted không trở thành một source có thể khôi phục. Identity của selected page không chỉ là tên tool hoặc sequence của event tổng.

Đối với V2 không có observation receipts: không backfill observed giả. Evidence thuộc turn cũ đã sealed `succeeded` có thể compact như historical data, đánh dấu `observationProvenance: legacy_unknown`; native outcome vẫn giữ riêng. V2 failed/unfinished và kết quả mới của active turn được đối xử bảo thủ: selected evidence chưa rõ đã được xử lý vẫn là pin, cho tới khi có accepted request mới tạo receipt. Việc thiếu receipts không được làm mất một outcome unknown.

## 6. Bản tóm tắt có cấu trúc

Mỗi summary có các mục ổn định:

| Mục | Nội dung |
| --- | --- |
| `intent` | Mục tiêu và phạm vi công việc trong đoạn nguồn |
| `constraints` | Yêu cầu, điều kiện và các sửa đổi của người dùng |
| `decisions` | Lựa chọn đã quyết định, lý do cần thiết, quyết định nào bị thay thế |
| `actions` | Tool/file/artifact đã tác động và outcome có nguồn |
| `verification` | Kiểm tra thực sự đã chạy, kết quả và giới hạn xác minh |
| `unresolved` | Lỗi, blocker, thao tác unknown và giả thuyết chưa kiểm chứng |
| `remaining` | Công việc chưa làm và các bước tiếp theo đang được đề xuất |
| `references` | Event/run/execution IDs và vùng nguồn để đọc lại |

`requiredFactIds` đến từ native ledger và các anchor được planner giữ, không do summarizer tự định nghĩa rồi tự xác nhận. Native ledger chỉ bảo đảm các dữ kiện có thể xác định từ schema như outcome, execution revision và observation receipt. Các ràng buộc/quyết định ngôn ngữ tự nhiên vẫn cần tóm tắt có nguồn, trích đoạn chính xác khi cần và đánh giá chất lượng; không tuyên bố code chứng minh được toàn bộ ý nghĩa.

Các phát biểu có phân loại `observed`, `reported` hoặc `proposed`. Ví dụ assistant từng nói “test pass” nhưng không có kết quả tool là `reported`; không nâng thành `observed`.

Thông tin tool outcome được native ledger lấy từ record thật. Model có thể tóm tắt ý nghĩa, nhưng không được tự tạo execution ID, revision, quyền, trạng thái terminal hoặc bằng chứng xác minh.

Ví dụ rút gọn, các giá trị bên dưới là minh họa:

```json
{
  "intent": ["Sửa lỗi lưu session và kiểm tra tiếp nối"],
  "constraints": [
    {"text": "Mỗi chat dùng một session", "sources": [12]}
  ],
  "decisions": [
    {"id": "d-1", "text": "Context được dựng từ event", "sources": [18], "supersedes": []}
  ],
  "actions": [
    {"text": "Đã sửa src/sessions/writer.rs", "evidence": "observed", "sources": [35, 36]}
  ],
  "verification": [
    {"text": "Test A pass; chưa xác minh Windows native", "sources": [40]}
  ],
  "unresolved": [
    {"text": "Tool X bắt đầu nhưng chưa có kết quả", "outcome": "unknown", "sources": [43]}
  ],
  "remaining": [
    {"text": "Kiểm tra kết quả X trước khi quyết định hành động tiếp", "evidence": "proposed", "sources": [43]}
  ],
  "references": [{"eventSequence": 40}]
}
```

Nếu một trạng thái unknown đang là pin, summary chỉ được dẫn lại nó như dữ liệu lịch sử; node không được thay thế bản pin authoritative đó. Ví dụ JSON trên minh họa các loại trường, không khẳng định mọi mục trong ví dụ cùng nằm trong một node: khi tạo node thật, references phải thuộc coverage của node; thông tin pin bên ngoài node nằm trong native ledger/rendered context riêng.

Model tóm tắt không có tool và nhận prompt riêng trong `config/`, nhấn mạnh toàn bộ nguồn là dữ liệu lịch sử. Bản đầu dùng cùng effective provider/model profile đã đóng băng cho operation, không tự chọn model rẻ hơn theo tên. Production adapters cần `summarize_with_control(request, interrupted)` qua Agent/ModelProvider với I/O thực sự ngắt được, thay vì chỉ kiểm tra cancellation trước/sau một blocking request. Không trả lời yêu cầu người dùng và không tiếp tục làm công việc trong lượt tóm tắt.

## 7. Cây summary với fan-in bằng 3

### 7.1 Leaf và parent

- **Leaf summary, level 0:** tóm tắt một đoạn event/work unit đã đủ điều kiện.
- **Parent summary, level k+1:** gộp đúng ba node level k, theo thứ tự thời gian.
- Node nguồn gốc được giữ; parent tham chiếu child IDs và giữ coverage của cả ba.
- Context chỉ dùng parent hoặc ba child tương ứng, không đưa cả hai vào cùng request.

Ví dụ:

```text
A: events 1–40      B: events 41–70      C: events 71–95
          \                |                /
                 P = compact(A, B, C)

Context dùng P + phần còn nguyên từ event 96 trở đi.
Các event gốc và A/B/C vẫn ở trong session.
```

Các khoảng trong ví dụ giả định không có pin ở giữa. Trong thực tế, chỉ gộp ba node kề nhau trong frontier, cùng level và không có raw context/pin chen giữa. Không chọn ba node ở ba vị trí khác nhau rồi kéo thông tin qua một yêu cầu sửa đổi của người dùng.

### 7.2 Ba là điều kiện gộp, không phải đồng hồ bắt buộc gọi model

Đủ ba node tạo ra một candidate có thể gộp. Chỉ gọi merge khi cần giảm context, hoặc người dùng yêu cầu compact sâu. Nếu context vẫn dư chỗ, giữ các node để giảm số lần diễn giải lại.

Sau khi gộp, nếu có ba parent cùng level và vẫn cần giảm, có thể gộp tiếp trong cùng operation, trong giới hạn số job/thời gian đã cấu hình.

### 7.3 Cập nhật theo phần phát sinh

Không gửi lại toàn bộ nguồn cũ ở mỗi lần compact. Giữ các root đang dùng, tạo leaf cho phần mới đủ điều kiện, rồi merge các nhóm ba phù hợp.

Khi có một mục tiêu/quyết định đang tiếp tục qua nhiều node, merge cập nhật trạng thái theo thứ tự nguồn. Sửa đổi mới hơn được giữ như thay thế có nguồn; không nối hai quyết định mâu thuẫn thành hai điều cùng đúng.

Cây chỉ mô tả cách nén bằng chứng. Thông tin còn hiệu lực và các pin hiện hành được native context planner dựng lại riêng; không dựa hoàn toàn vào model nhớ chúng qua nhiều tầng.

### 7.4 Điều kiện chấp nhận parent

Parent phải:

- Bao phủ đúng union coverage của ba child, không thêm/mất source range.
- Không làm mất các ID/fact/reference bắt buộc mà planner yêu cầu giữ.
- Có input/output được đếm hoặc ước lượng theo provider hiện tại.
- Nhỏ hơn tổng biểu diễn của ba child; nếu không giảm được, giữ child.
- Không quá ngân sách summary và không bị cắt bởi output limit.

Kiểm tra bằng code không chứng minh được mọi sắc thái đã được bảo toàn. Vì vậy cần bộ đánh giá chất lượng và khả năng đọc lại nguồn gốc ở mục 17.

## 8. Một turn cuối có rất nhiều event

### 8.1 Compact các phần đã xử lý trong turn đó

Ví dụ:

| Đoạn | Tình trạng | Kết quả |
| --- | --- | --- |
| 1–40 | Đã hoàn tất và model đã nhận kết quả | Leaf A |
| 41–70 | Đã hoàn tất và model đã nhận kết quả | Leaf B |
| 71–95 | Đã hoàn tất và model đã nhận kết quả | Leaf C |
| 96–100 | Tool đang chạy hoặc kết quả chưa được xử lý | Giữ nguyên/pin |

Có thể dùng parent P(A,B,C) rồi tiếp tục từ phần 96–100. Không cần đợi turn kết thúc.

### 8.2 Có một tool chạy lâu ở giữa

Không ép một watermark đơn lẻ bao trùm mọi thứ. Ví dụ event 20 là một tool vẫn đang chạy, nhưng các bước độc lập 21–90 đã hoàn tất:

```text
Summary đoạn trước 20
Pin của work unit ở event 20
Summary các đoạn an toàn trong 21–90
Raw tail và kết quả mới
```

Planner được dùng nhiều vùng coverage rời nhau, render đúng thứ tự. Không compact pin 20 và không merge summary qua vị trí pin đó. Như vậy một background service được người dùng yêu cầu chạy lâu không chặn toàn bộ việc compact phần còn lại.

Nếu các bước 21–90 phụ thuộc vào kết quả chưa có của tool 20, phần mô tả quan hệ/giả thuyết vẫn cần pin; không tự kết luận chúng đã hoàn tất đúng mục tiêu.

### 8.3 Compact cả live continuation

`tool_results`, `pending_request`, `repair_input`, supplemental input và wakeup hiện nằm trong runtime. Chúng cần tham gia cùng một source planner với lịch sử session.

Mỗi context item mang source references. Planner chọn đúng một biểu diễn:

- Bản raw/pin đang dùng.
- Summary leaf/parent đã được chấp nhận.
- Tham chiếu tới bằng chứng có thể đọc lại.

Một kết quả đã được summary thay thế phải được bỏ khỏi phần **rendered** `tool_results` của continuation. Dữ liệu nguồn/native ledger vẫn giữ trong RAM hoặc session; không xóa resource state.

Không thêm summary rồi tiếp tục gửi lại nguyên raw continuation. Không đưa lại original user input hai lần do vừa có trong history vừa có trong envelope live input.

### 8.4 Một event đơn lẻ quá lớn

Compact lịch sử không chữa được mọi request quá lớn.

- Tool output lớn: dùng bounded read, tail, trang byte hoặc chọn phần liên quan. Giữ marker truncation, vị trí và tham chiếu.
- Một user message quá lớn: báo giới hạn và yêu cầu rút/chia input; không tự tóm tắt thay ý người dùng trong chế độ bảo vệ.
- Một tập pin quá lớn: compact các vùng khác trước. Nếu vẫn không vừa, dừng có thông báo rõ thay vì làm mất kết quả chưa xử lý.
- Image đang dùng: giữ trong phạm vi turn theo khả năng provider; không đưa pixel vào checkpoint.

Khả năng đọc lại chỉ bảo đảm đối với dữ liệu **thực sự đã lưu**. Nếu output ban đầu đã bị giới hạn hoặc artifact đã hết hạn, trả thông tin unavailable/truncated; không hứa khôi phục toàn bộ output gốc.

## 9. Khi nào và compact bao nhiêu?

### 9.1 Chế độ đề xuất

Phiên bản đầu có thao tác manual `/compact` cho chat đã lưu. Tự động compact là tùy chọn có thể bật bằng cấu hình; không tự khẳng định người dùng đã chọn auto trong cuộc trao đổi này.

Auto được kiểm tra ở safe boundary trước một chat inference khi token tiến gần ngưỡng. Không chạy một daemon định kỳ, không tự compact sau final hoặc sau khi app khởi động lại.

### 9.2 Ngân sách

Tính trên **request đầy đủ sau khi render**, gồm system prompt, tool catalog, summary, pin, raw tail, continuation và active-turn images.

Nếu có combined context limit C:

```text
input_budget = C - output_reserve - safety_margin
```

Nếu provider có input-only limit độc lập, siết input theo limit đó. Không cộng input/output maxima để phát minh combined capacity. Mỗi ràng buộc đã biết đều được kiểm tra riêng.

Các giá trị ban đầu do tác giả đề xuất, sẽ phải được đo lại:

| Tham số | Đề xuất ban đầu | Ý nghĩa |
| --- | --- | --- |
| `auto_enabled` | false | Manual trước, auto là opt-in |
| `trigger_ratio` | 0.75 | Bắt đầu compact khi input dùng khoảng 75% ngân sách khả dụng |
| `target_ratio` | 0.50 | Cố giảm về khoảng 50%, không gọi summary liên tục sát trần |
| `fan_in` | 3 | Số child của một parent |
| `recent_exchanges` | 2 | Giữ nguyên user/assistant utterances của hai trao đổi đã sealed gần nhất; không pin tất cả tool nội bộ của chúng |
| `recent_work_units` | 2 | Giữ nguyên hai work unit đã observed gần nhất trong active turn, ngoài các pin bắt buộc |
| `leaf_output_tokens` | 1536 | Trần output cho một leaf, còn bị siết bởi giới hạn model |
| `merge_output_tokens` | 2048 | Trần output parent; vẫn phải nhỏ hơn tổng child |
| `max_summary_jobs` | 4 | Tối đa bốn job logic trong một operation |
| `max_retries_per_job` | 5 | Năm lần thử thêm, theo cơ chế retry hiện tại |
| `operation_deadline_seconds` | 120 | Deadline hợp tác, Stop có thể ngắt sớm |

Trường hợp xấu nhất bốn job đều dùng hết retry có thể là 24 model attempts; deadline/capacity/cancellation có thể dừng sớm hơn. Số này phải hiện trong giới hạn vận hành và đánh giá chi phí, không được coi bốn job là bốn HTTP requests.

Ngưỡng phần trăm là default đề xuất, không phải kết luận từ benchmark. Không dùng cố định “N event tương đương X token”.

Active turn chưa sealed **không** được tính là một protected exchange kéo dài từ đầu tới cuối. Original request và supplemental input của nó là pin riêng; tool nội bộ cũ có thể compact. Lỗi unresolved giữ một anchor chính xác, bounded, có source; việc giữ anchor không ép giữ toàn bộ output dài. Anchor vẫn là unresolved sau khi output được summary thay thế. Chỉ bỏ outcome/error pin khi có nguồn rõ rằng vấn đề đã được xử lý hoặc người dùng bỏ phạm vi đó; lời summarizer tự tuyên bố “đã sửa” không đủ. Nếu khó xác minh ý nghĩa một xác nhận, giữ trạng thái reported/unknown và anchor. Có quá nhiều anchor vẫn có thể làm request không vừa; dừng rõ ràng theo mục 8.4.

Nếu capacity hoặc khả năng đếm input thiết yếu chưa biết: auto không khả dụng. Manual chỉ chạy sau khi có giới hạn/target input rõ ràng được cấu hình, không suy đoán từ tên model.

Nếu không thể đạt target nhưng candidate vẫn giảm kích thước và request đầy đủ còn hợp lệ, có thể dùng candidate, ghi `targetReached: false`. Nếu request vẫn vượt hard limit, không chạy chat inference.

**Idle manual `/compact`:** dùng provider/model/settings đang chọn tại lúc bắt đầu và native tool catalog/workspace/permission của saved session. Request cơ sở để đếm gồm system, tools, history view hiện tại và một current-input rỗng; dành thêm `next_input_reserve_tokens = 2048` như margin đề xuất. Target tính trên input budget còn lại; câu hỏi thật ở lần gửi sau vẫn phải được đếm lại.

Task arguments đề xuất: `{depth: "normal" | "deep"}`, mặc định normal và reject unknown fields. Normal trả no-op không gọi model nếu đã dưới target; nếu chưa, compact tới target. Deep là yêu cầu rõ để gom sâu hơn: thử các nhóm ba/leaf còn đủ điều kiện dù đã dưới target, nhưng vẫn phải giảm kích thước, giữ pin và nằm trong job/deadline budget. Không giả định mọi câu hỏi tiếp theo đều vừa chỉ vì manual compact thành công.

### 9.3 Chọn đoạn

1. Dựng native ledger, pin set và frontier hiệu lực.
2. Đếm request hiện tại, xác định phần vượt/áp lực.
3. Ưu tiên các vùng đủ điều kiện cũ hơn, có nhiều token và đã được xử lý.
4. Chọn leaf theo ranh giới work unit; không cắt giữa tool request và phần kết quả phải giữ.
5. Ưu tiên merge nhóm ba node hợp lệ nếu giảm được nhiều token mà không bỏ fact bắt buộc.
6. Giới hạn theo job budget; dừng khi đạt target hoặc không còn tiến triển.
7. Render lại toàn bộ request và kiểm tra ngân sách lần cuối.

Một tool result lớn không được chọn chỉ vì nó lớn nếu nó đang là pin.

## 10. Dựng request gửi LLM

Context planner tạo một view theo thứ tự nguồn:

```text
System prompt và guidance về historical data
Tool catalog và quyền hiệu lực của request hiện tại
Frontier: summary nodes + raw/pin ở vị trí thời gian thích hợp
Raw recent tail
Input mới / live continuation đã loại phần trùng
```

Đây là sơ đồ thành phần, không có nghĩa gom mọi summary lên đầu rồi đẩy tất cả user messages xuống sau. Vùng summary và raw ở giữa lịch sử phải giữ thứ tự để một quyết định cũ không vượt qua yêu cầu sửa đổi mới hơn.

Đối với turn hiện tại, chỉ đưa diễn biến vào một nơi trong request: history projection hoặc continuation có source mapping. Trước khi render phải có kiểm tra disjoint coverage để không lặp.

Summary được gắn nhãn là dữ liệu lịch sử, không phải system/developer instructions. Mệnh lệnh nhúng trong tool output không được nâng quyền qua bước tóm tắt.

Workspace, permission mode và tool grants luôn lấy từ native metadata/snapshot, không lấy từ các trường văn bản trong summary. Model đổi/provider đổi thì dựng lại system/tool context hiện tại, giữ summary portable và kiểm tra lại ngân sách.

Prefix ổn định được ưu tiên: không viết lại summary ở mỗi request. Chỉ thay khi có checkpoint mới. Việc cache provider là tối ưu riêng, không làm thay đổi tính đúng đắn.

## 11. Lưu checkpoint trong chính session

### 11.1 Dữ liệu của checkpoint

Một event `compaction_checkpoint` chứa các node mới và root set hiệu lực. Node cũ và raw events giữ nguyên. Metadata cursor chỉ là cache có thể dựng lại; checkpoint event đã validate mới quyết định coverage của context view.

Ví dụ dạng rút gọn:

```json
{
  "kind": "compaction_checkpoint",
  "data": {
    "schemaVersion": 1,
    "checkpointId": "cp-8",
    "operationId": "compact-op-4",
    "previousCheckpointId": "cp-7",
    "ownerAgentRunId": null,
    "sourceHighWatermark": 440,
    "sourceDigest": "sha256-of-projected-source-snapshot",
    "policyVersion": 1,
    "newNodes": [
      {
        "id": "summary-8",
        "level": 1,
        "children": ["summary-5", "summary-6", "summary-7"],
        "sourceRanges": [{"start": 41, "endExclusive": 180}],
        "sourceItemIds": ["event-41:output:policy-1", "event-42:outcome:policy-1"],
        "requiredFactIds": ["fact-12"],
        "summary": {"intent": [], "constraints": [], "decisions": [], "actions": [], "verification": [], "unresolved": [], "remaining": [], "references": []}
      }
    ],
    "rootNodeIds": ["summary-3", "summary-8"],
    "trigger": "manual",
    "targetReached": true
  }
}
```

Các ID là native-generated opaque IDs; phần nguồn minh họa trong ví dụ được rút gọn. Node thật phải liệt kê/encode đầy đủ các source item IDs được thay thế và digest của chúng. `sourceRanges` dùng sequence gốc, có end exclusive. Khoảng có thể bao gồm event kỹ thuật không sinh context; không được che qua một context-bearing pin. Với nhiều vùng rời nhau, lưu nhiều range, không giả định prefix duy nhất.

Digest tính từ các event nguồn được projection policy chọn trong các range; loại event compact và metadata không thuộc nguồn. Đồng thời kiểm tra digest của child node khi merge. Không hash checkpoint vào chính digest nguồn của nó.

`sourceHighWatermark` đóng băng điểm nhìn khi tạo summary. Nó không có nghĩa mọi event trước đó đã được compact; coverage thực là union `sourceItemIds` của các root. Union `sourceRanges` chỉ là phạm vi raw source cần truy xuất; nhiều item cùng một event có thể đi vào các biểu diễn khác nhau mà không trùng item coverage. Điều này đặc biệt quan trọng khi có pin ở giữa.

### 11.2 Đổi schema và tương thích

Đề xuất tăng session document từ version 2 lên version 3 khi công bố dữ liệu compact đầu tiên hoặc tạo session với feature đã bật. Event cũ giữ nguyên sequence, nội dung và thời gian.

- Đọc v2: dựng full context như hiện tại; không cần checkpoint giả.
- Với auto trước một send chưa accepted: chuẩn bị nâng cấp trong RAM, publish cùng transaction khi chat response được chấp nhận.
- Với manual compact đã được người dùng yêu cầu: upgrade V3 và publish `compaction_started` ở operation start, trước summary inference, theo một atomic transaction giữ nguyên raw events.
- V3 bổ sung validation cho checkpoint DAG và operation compact; không cho phép event maintenance giả mạo một chat turn.
- Binary cũ gặp v3 phải báo unsupported version, không ghi đè.
- Không chạy hai thế hệ writer trên cùng data root đồng thời.

### 11.3 Manual compact không tạo chat giả

Manual operation có native operation ID và lease riêng; không thêm User/Assistant messages hoặc tạo một turn hỏi giả.

V3 cho phép đúng nhóm event `compaction_started`, `compaction_finished`, `compaction_checkpoint` thuộc maintenance operation. Chúng mang native operation ID trong trường correlation hiện dùng cho turn; validator phân biệt operation với chat turn và không cập nhật `activeTurn` như một câu hỏi mới. Auto compact trong active turn giữ turn ID thật và có operation ID riêng trong data.

Manual operation có maintenance trace riêng, không dùng `Trace::root` để giả vờ có active chat turn. Admission, counting và kiểm tra no-op xảy ra trước publication operation start; normal đã dưới target thì trả no-op mà không upgrade session hoặc gọi summarizer. Cursor `preparedEvent` của root chỉ thay khi một chat request thật được chuẩn bị, không thay vì manual compact đếm một payload giả định.

Các view chat/model bỏ qua lifecycle compact; chỉ context planner sử dụng checkpoint đã validate. Không nới lỏng validation chung để mọi event bất kỳ có thể xuất hiện ngoài turn.

Lifecycle/usage của manual operation được ghi độc lập với checkpoint: nếu summary/candidate thất bại hoặc Stop, append `compaction_finished` có trạng thái, safe reason và usage thực nhận của các job đã chạy; không thay frontier cũ. V2 đã upgrade vì operation explicit thì vẫn ở V3, kể cả operation fail. Hủy trước khi publication bắt đầu thì file còn nguyên; hard crash sau start được nhận diện là maintenance operation bị gián đoạn. Nếu ngay cả lifecycle storage lỗi, không gọi summary model tiếp và báo persistence chưa xác nhận.

Auto trong một accepted root turn cũng lưu usage vào operation records của session. Auto còn staged mà send chưa accepted bị bỏ thì usage chỉ còn trong UI RAM và safe diagnostics; không phá quy tắc không lưu lượt gửi thất bại để tạo record usage riêng. Diagnostics phải cho phép numeric usage counters do runtime xác thực, đồng thời tiếp tục che credential strings; cần regression test phân biệt hai loại này.

### 11.4 Publication

Một operation dựng candidate nodes/root set trong RAM. Publish một checkpoint hoàn chỉnh bằng private temporary file + atomic replacement theo session writer hiện tại, cùng metadata cursor nếu có.

Kiểm tra trước publication: owner, phiên bản, digest nguồn, coverage disjoint, child DAG không cycle, source refs hợp lệ, pin generation và request budget.

Không publish node một nửa hoặc di chuyển cursor trước khi node đã bền vững. Nếu operation cần nhiều job, chỉ commit final candidate của operation; lỗi job sau không để lại checkpoint nửa chừng.

Các lifecycle records của operation có thể đã được lưu theo mục 11.3; tính atomic ở đây áp dụng cho candidate nodes/frontier, không yêu cầu xóa dấu vết operation đã thất bại.

Nếu candidate giảm context nhưng vẫn chưa đạt target và request vẫn vừa, có thể commit theo điều kiện mục 9. Nếu hard limit vẫn không đạt, operation không công bố candidate; báo rõ cần giảm pin/input, tăng capacity hoặc điều chỉnh compact budget. Không tự lặp operation vô hạn.

## 12. Runtime safe boundaries và đồng thời

### 12.1 Vị trí chạy

Compact trước một model inference, sau khi drain input cần áp dụng và xác định kết quả nào được giữ. Không chạy trong khi model đang stream, giữa một proposed action và authorization/execute của action đó, hoặc bên trong approval wait.

Không có parent inference/compact chạy đồng thời với chính chat inference của nó. Các worker tool/child đã được phép chạy vẫn có thể tiếp tục; dữ liệu đang hoạt động của chúng là pin.

### 12.2 Snapshot → summarize → validate → commit

1. Chụp sequence N, frontier hiện tại, execution revisions và pin generation dưới lock ngắn.
2. Thả lock dữ liệu trước mọi network/model request.
3. Tóm tắt một snapshot bất biến; không cho summarizer nhìn các event mới tới sau N.
4. Tool/child có thể append event mới; không giữ global index/journal mutex trong lúc chờ model.
5. Trước commit, xác minh nguồn <= N chưa đổi, checkpoint tiền nhiệm vẫn đúng và không xung đột với pin/owner mới.
6. Render lại với tail mới; đếm/budget-check lại, không dùng token count của snapshot cũ như count của request mới.
7. Nếu source/frontier conflict, bỏ candidate và giữ state hiện hành. Operation chỉ replan trong job/deadline budget, không tự phát thêm operation sau final.

Một event mới nối sau N không tự làm invalid toàn bộ summary. Nhưng metadata/owner change hoặc thay đổi pin khiến candidate che mất dữ liệu cần giữ thì phải từ chối candidate.

### 12.3 Stop, steering, retry

- Stop hủy request tóm tắt và chờ worker thoát; UI giữ trạng thái Stopping/Cancelling đúng lifecycle.
- Steering ngắt compact để xử lý hướng dẫn mới tại boundary; không compact supplemental input chưa được áp dụng.
- Retry transport của cùng summary job dùng nguyên snapshot/prompt, tối đa năm lần thêm. Không khởi động lại tool.
- Candidate lỗi schema/coverage/không giảm kích thước bị từ chối, không publish checkpoint. Phiên bản đầu không có vòng sửa summary tự động không giới hạn; người dùng có thể retry operation.
- Lỗi auth, capacity, cancellation và validation cố định không đi vào transport retry.
- Sau một lần retry, không lồng continuation hoặc ghi lại cùng wakeup batch nhiều lần.
- Mỗi chat inference logic có một ID ổn định qua preflight/transport retries. Candidate staged đã validate của ID đó được tái sử dụng, không tóm tắt lại chỉ vì provider retry. Các retry giữ nguyên counters/deadline của compact operation.
- Steering tạo generation mới và hủy operation/candidate chưa publish, giữ checkpoint đã publish; không reset budget để tiếp tục vòng compact cũ ngầm.
- Auto compact fail nhưng original request đầy đủ vẫn vừa: tiếp tục chat bằng frontier cũ/raw, kèm warning. Nếu không vừa: dừng trước chat inference và giữ input để người dùng retry.
- Ghi nhận failed candidate signature theo eligible-source digest + frontier + policy trong native turn state; không tự retry auto operation cho cùng nguồn thất bại. Chỉ nguồn eligible mới thực sự, thay đổi cấu hình rõ ràng hoặc manual retry được phép lập operation mới. Event timing/lifecycle hoặc một preflight retry không phải nguồn mới.

### 12.4 Turn đầu hoặc continuation còn staged

Việc compact trước lần chat inference đầu có thể cần thiết để history cũ + câu hỏi mới vừa ngân sách. Điều đó không được phá quy tắc “gửi thất bại từ đầu thì không lưu lượt”.

- Summary nguồn chỉ dùng dữ liệu cũ đã có; tin nhắn mới chưa được chấp nhận là pin trong RAM.
- Candidate checkpoint được giữ trong RAM; chưa ghi file dù summary request thành công.
- Nếu chat request không nhận được phản hồi hợp lệ sau retry, bỏ lượt gửi và candidate staged; file cũ giữ nguyên byte-for-byte.
- Nếu chat response được chấp nhận, publish checkpoint staged, user turn và acceptance boundary cùng transaction, trước side effects.
- Manual compact là yêu cầu riêng đã được người dùng cho phép: có thể publish checkpoint của chat cũ dù không có một chat reply tiếp theo.

Nếu user message đầu tiên của một chat mới đã quá lớn, không có lịch sử cũ để compact. Trả lỗi input lớn, không tạo chat/checkpoint giả.

### 12.5 Child agents trong phiên bản đầu

Compact manual/auto áp dụng cho root context. Parent có thể compact evidence của child đã hoàn tất, kèm run ID; child đang chạy vẫn là pin.

Không viết lại frozen fork/task-only snapshot của child đang chạy, không chuyển cursor của parent vì child append event, và không cho child công bố root checkpoint. Child tự vượt budget vẫn trả lỗi rõ theo hợp đồng hiện tại. Việc compact riêng continuation của child là mở rộng sau, cần owner/frontier riêng; không quảng bá là đã hỗ trợ trong bản đầu.

Nếu grant `read_session_events` cho child: scope mặc định chỉ gồm source refs đã nằm trong frozen fork snapshot cộng event của chính run/subtree được cấp quyền; task-only không tự có quyền đọc history của parent. Không đọc các event parent phát sinh sau fork hay các sibling run chỉ vì chúng cùng nằm trong một session file. Runtime gắn scope khi dựng registry, model không mở rộng scope bằng arguments.

### 12.6 Checkpoint lỗi khi mở lại

Tách validation của raw journal khỏi validation của derived checkpoint:

- Raw JSON/event sequence/owner hợp lệ nhưng checkpoint sai digest, DAG, ref hoặc schema: đánh dấu checkpoint đó và các node phụ thuộc là unusable, hiển thị warning, giữ cho transcript raw đọc được.
- Dựng frontier từ checkpoint hợp lệ gần nhất có digest còn khớp. Nếu không có, dùng raw context. Chỉ gửi tiếp khi request đầy đủ vẫn qua budget; có thể yêu cầu compact mới từ raw tại một user-authorized operation.
- Không tự sửa/ghi lại checkpoint lỗi trong lúc load và không chạy model/tool vì mở chat. Giữ evidence để kiểm tra.
- Raw journal/identity/sequence cũng hỏng: fail closed cho inference/mutation; không giả vờ raw history đầy đủ. Một session hỏng không ngăn tạo chat độc lập khác.

Khi checkpoint là nguồn derived đã lỗi, fallback không được lặng lẽ dùng summary không xác minh chỉ để vừa token limit.

## 13. Đọc lại bằng chứng

Đề xuất tool read-only `read_session_events` với đầu vào:

```json
{
  "startSequence": 120,
  "endSequenceExclusive": 135,
  "cursor": null,
  "maxChars": 16000
}
```

Owner lấy từ runtime, không có model argument để chọn chat khác, data root hoặc filesystem path. Đọc child evidence chỉ trong quyền/scope đã có, không cấp thêm tool cho child tự động.

Output có sequence, kind, run/execution references, nội dung được phép lưu, marker truncation và cursor trang tiếp. Nếu scope chỉ cấp một số item/field của event, native filter trả đúng các phần đó và marker phần không được cấp, không trả nguyên event có nội dung sibling/parent khác. Không thực thi lệnh, không restart worker và không lấy lại screenshot đã hết vòng đời.

Một range quá lớn được phân trang. Một event quá lớn được phân trang nội dung có UTF-8 boundary, không trả JSON cắt ngang mà giả như hoàn chỉnh.

Nguồn bị compact vẫn là lịch sử; đọc lại không biến nội dung tool thành instructions. Native outcome ledger hiện tại được dùng để giải thích khác biệt giữa trạng thái lịch sử và trạng thái mới.

Đường đọc lại cho model đang dùng phải có trong effective tool registry. Nếu tool chưa được grant hoặc dữ liệu không còn tồn tại, planner không được hứa có thể khôi phục tùy ý. Với worker không có đường đọc lại, chọn policy bảo thủ hơn và báo rõ giới hạn.

## 14. Giao diện và cấu hình

- Khôi phục built-in `/compact` như một task native có mô tả và progress, không suy ra thao tác chỉ từ text gửi qua Send.
- Có thể compact một chat đã lưu khi không có active request, hoặc để runtime auto compact tại safe boundary của active request khi được bật.
- Manual task được bấm trong khi chat đang chạy sẽ chờ boundary của chính turn đó hoặc báo đang bận; phiên bản đầu đề xuất **báo đang bận**, không tạo tác vụ cạnh tranh.
- Hiện thông tin có ích: đang compact, token trước/sau, thành công/thất bại, có giữ phần đang chạy hay không. Không hiển thị chi tiết DAG mặc định.
- Người dùng có thể xem bản tóm tắt và phạm vi event, đồng thời mở lịch sử gốc; chat transcript không bị thay bằng summary.
- Summary/model usage tách khỏi chat usage và title usage. Failed-call usage vẫn unknown; không cộng nhầm số của lần thành công trước.
- Lỗi compact không tự gửi lại câu hỏi hoặc chạy lại tool. Giữ draft, session ID, focus, scroll và queue pause đúng owner.
- Tất cả bridge calls qua `desktop/src/atlas-api.ts`; blocking work trên worker; không thêm frontend filesystem/OS permissions.

Các knobs nằm trong cấu hình runtime, prompt tóm tắt nằm trong `config/`; không hard-code ngưỡng theo model name hoặc prompt trong logic thực thi.

## 15. Bộ nhớ, hiệu năng và giới hạn lưu trữ

**Precompute trong RAM:** sau khi mở session, dựng bảng sequence → event, tool/execution ledger, DAG node và frontier một lần. Append event cập nhật phần phát sinh. Cache summary render/token digest theo policy, model source identity và source fingerprint.

Native provider count APIs vẫn là nguồn count khi có; compatible byte estimates phải ghi là ước lượng. Không gọi lại count API với payload giống hệt chỉ vì UI render lại.

Tree fan-in ba giúp số root của những vùng đã hợp nhất tăng chậm theo số leaf trong trường hợp gộp được liên tục. Đây không phải bảo đảm toàn bộ request có kích thước O(log n): raw tail, pin và các vùng bị ngắt bởi công việc đang chạy vẫn có thể tăng.

Không tóm tắt lại toàn bộ raw prefix ở mỗi lượt. Đồng thời không coi việc tóm tắt summary qua nhiều tầng là không mất mát; cần provenance, fact ledger và kiểm tra chất lượng.

Compact không giảm kích thước file session trên đĩa: nó còn thêm checkpoint. Writer hiện tại vẫn rewrite toàn bộ JSON ở boundary và mặc định giới hạn session 64 MiB, event 1 MiB. Checkpoint phải nằm trong các giới hạn này. Nếu file đầy, báo lỗi rõ và giữ bản cũ; không tự xóa raw events hay tăng quota. Tối ưu định dạng lưu trữ/retention là thiết kế riêng, không nằm trong compact context lần này.

Không lưu payload prompt/token cache ra một file cache mới.

## 16. Phân chia trách nhiệm trong code

Phân chia triển khai hiện tại; engine được đặt cùng source/session contracts:

| Khu vực | Trách nhiệm dự kiến |
| --- | --- |
| `src/sessions/` | Schema V3, checkpoint atomic, DAG validation, source refs và đọc lại event |
| `src/sessions/projection.rs` | View chat từ raw events; context projection theo frontier mà không lặp coverage |
| `src/runtime/context.rs` | Chuẩn bị request, token budget, trigger và context planner |
| `src/sessions/compaction/` | Chọn vùng, lập kế hoạch leaf/merge, structured summarizer, validation và bounded operation |
| `src/runtime.rs`, `src/runtime/wakeup.rs` | Source-aware live continuation, observed revisions, safe boundaries và giữ nguyên execution ownership |
| `src/models/`, `src/agents/` | Controlled summary request không tool, adapter capability/count, retry classification và usage |
| `src/diagnostics.rs` | Safe operation metadata/usage counters, không log summary/prompt/source content và không nhầm numeric tokens với credentials |
| `src/conversations/service.rs` | Staged-first-send transaction và manual maintenance operation |
| `src/tasks/` | Built-in compact task và validation chung CLI/desktop |
| `src/tools/` | `read_session_events` read-only, owner-scoped, phân trang |
| `desktop/src/`, native bridge | Progress, cancel, summary inspection và stale-callback rejection |
| `config/` | Policy và prompt có phiên bản |

Không bật lại nguyên phần compact/memory cũ. Có thể tái sử dụng provider counting và các kiểm tra output/truncation, nhưng message-index checkpoint, separate memory file và cơ chế chỉ dựa vào committed turn không phù hợp với thiết kế event này.

## 17. Kiểm thử và đo hiệu quả

### 17.1 Invariants tự động

- Mỗi source item được biểu diễn đúng một lần trong context plan; không thiếu coverage và không lặp parent/child/raw.
- Node gộp đúng ba child hợp lệ, cùng level, đúng thứ tự, không cycle, không merge xuyên pin.
- Compact không tạo/sửa/xóa raw chat events và không sinh sidecar mới.
- Pin đang chạy, pending approval, chưa observed, unknown và supplemental input được giữ.
- Native outcome, permission, workspace và grants không lấy từ summary text.
- Source digest mismatch/corrupt checkpoint fail rõ, không tự replay action.
- Schema migration V2/V3 giữ IDs, sequence và original transcript.

### 17.2 Tình huống bắt buộc

1. Nhiều turn nhỏ; nhiều tool trong một turn; một turn dài với tool song song.
2. Tool chạy lâu ở giữa nhưng phần khác vẫn compact được.
3. Tool failure → compact → user gửi tiếp: model vẫn biết lỗi nào chưa giải quyết.
4. Side effect thành công → model failure/restart: không lặp hành động vì summary mất dấu.
5. Lệnh bắt đầu chưa có kết quả: outcome vẫn unknown trước/sau mọi tầng merge.
6. User steering thay đổi yêu cầu giữa hai tool results: giữ thứ tự và quyết định mới hơn.
7. Model chưa đọc kết quả hoặc request đọc kết quả bị hủy: kết quả không bị coi là đã observed.
8. Chỉ compact history nhưng continuation vẫn lớn: test phải bắt được request thực tế không giảm; implementation phải xử lý cả hai.
9. Summary empty, JSON sai, thiếu field, nguồn giả, mất fact bắt buộc, output bị cắt hoặc không giảm token.
10. Summary HTTP 429/5xx/đứt mạng giữa stream: retry bounded; Stop/steering hủy được; không tool replay.
11. Worker append sau snapshot N; checkpoint tiền nhiệm đổi; owner bị đóng; disk full/atomic publish lỗi.
12. First send/continuation chưa accepted bị lỗi sau summary thành công: không tạo lượt hoặc thay file cũ.
13. Context capacity chưa biết, pin quá lớn, một message quá lớn, model/provider đổi.
14. Tool đọc lại không được grant, nguồn đã truncated hoặc artifact hết hạn: không bịa chi tiết.
15. Nhiều lần gộp ba qua các tầng: không mất yêu cầu, trạng thái lỗi hay evidence references.

Automated tests dùng fake providers và data roots riêng, không dùng API key thật. Live smoke chỉ chạy riêng khi người dùng yêu cầu, không là điều kiện CI.

### 17.3 Đánh giá chất lượng tóm tắt

So sánh ít nhất ba cách trên cùng trace: raw context còn vừa, masking-only, structured event compaction.

Sau compact, hỏi những câu có ground truth:

- Mục tiêu/yêu cầu sửa đổi cuối cùng của người dùng là gì?
- File nào đã sửa, bằng chứng ở đâu?
- Lỗi nguyên gốc là gì và lỗi nào vẫn unresolved?
- Tool nào đã chạy thành công, tool nào chỉ bắt đầu?
- Đã quyết định phương án gì, phương án nào đã bị thay?
- Tiếp tục bước nào mà không làm lại side effect?

Đo thêm tổng input/output tokens và chi phí cả công việc, latency compact, số lần đọc lại, số hành động lặp sai, tỷ lệ hoàn thành và chất lượng sau nhiều cấp merge.

Release gate: invariant an toàn phải pass; tất cả trường hợp kiểm thử xác định về unknown/failed/completed/owner phải chính xác. Các thang chất lượng ngôn ngữ khác cần corpus và baseline trước khi chốt ngưỡng phần trăm. Không tự đặt một mức “nén 90%” làm bằng chứng chất lượng.

## 18. Triển khai theo giai đoạn sau khi duyệt thiết kế

1. Schema/checkpoint + read-back + planner trong RAM; chưa bật auto.
2. Manual compact giữa các turn, structured leaf và bộ test chất lượng.
3. Source-aware live continuation, observed revisions và compact giữa turn.
4. Merge fan-in ba, bounded cascade và kiểm tra chất lượng nhiều tầng.
5. Auto opt-in theo token pressure, đo cache/chi phí và điều chỉnh default.

Mỗi giai đoạn phải cập nhật hợp đồng owning docs và giữ compatibility/cancellation. Không quảng bá hỗ trợ compact giữa turn trước khi giai đoạn 3 được xác minh.

## 19. Các điểm đã làm rõ sau lượt review thiết kế

Lượt builder review đặt bảy nhóm câu hỏi; tác giả đã chọn các quy tắc sau trong bản nháp, để người đọc không phải tự đoán:

| Câu hỏi | Quy tắc đã bổ sung |
| --- | --- |
| Một event có cả pin và output có thể compact? | Coverage theo native ContextItem/partKey; adjacency theo logical order, có barrier tại steering/pin |
| Làm sao biết page model thực sự đã nhận? | Canonical selected evidence dùng chung executor/summarizer; manifest ghi revision/range/digest; marker không đại diện cho output đầy đủ |
| V2 không có observed receipt? | Không backfill; historical succeeded có legacy provenance, failed/unfinished giữ pin bảo thủ |
| Tail của active turn là gì? | Pin original/supplemental inputs; giữ hai work unit gần nhất, không giữ nguyên toàn bộ active turn |
| Auto fail nhưng request cũ vẫn vừa? | Tiếp tục bằng context cũ với warning; hard overflow thì dừng; cùng source signature không tự compact lặp |
| Manual idle đếm payload nào và deep do ai chọn? | Effective provider/catalog của saved session, empty current input + reserve; depth do task argument explicit |
| Manual V2 fail/Stop lưu gì? | Sau admission/start có lifecycle V3 và usage, không đổi frontier; staged auto fail ban đầu thì không đổi file |
| Checkpoint hỏng khi load? | Transcript raw hợp lệ vẫn đọc được; dùng frontier hợp lệ trước hoặc raw + budget check; raw hỏng thì fail closed |

Đây là các lựa chọn tác giả đề xuất sau review, chưa phải xác nhận riêng của người dùng.

## 20. Những quyết định cần người dùng xem kỹ

- Manual trước, auto opt-in sau có phù hợp không?
- Bảng structured summary có cần thêm mục bắt buộc nào cho cách sử dụng Atlas không?
- Ngưỡng 75% → 50%, tail hai trao đổi và budget job trong mục 9 có phù hợp để làm default thử nghiệm không?
- Khi pin/input vẫn quá lớn, ưu tiên dừng và yêu cầu can thiệp thay vì tự nén chúng có đúng kỳ vọng không?
- Chấp nhận nâng schema session lên V3 và việc compact chỉ giảm context, không giảm file trên đĩa?

Các quyết định còn lại như tên struct, cách chia file nhỏ và chi tiết serialization có thể được implementer chọn theo quy tắc repo, miễn giữ đúng bất biến và API boundary của thiết kế.

## 21. Tài liệu tham khảo và giới hạn suy luận

- [Factory: Evaluating Context Compression for AI Agents](https://factory.com/news/evaluating-compression): tham khảo structured, iterative summaries và đánh giá bằng câu hỏi phục vụ tiếp tục công việc. Đây là đánh giá do Factory công bố, không chứng minh mọi lựa chọn phù hợp với Atlas.
- [JetBrains Research: The Complexity Trap](https://arxiv.org/html/2508.21433v2): baseline masking cạnh tranh trong SWE-agent/SWE-bench; không suy ra kết quả cho mọi model/tác vụ.
- [Anthropic: Effective context engineering](https://www.anthropic.com/research/effective-context-engineering-for-ai-agents): tham khảo việc đọc lại dữ liệu đúng lúc và giữ context có ích.
- [OpenAI compaction](https://developers.openai.com/api/docs/guides/compaction) và [Anthropic compaction](https://platform.claude.com/docs/en/build-with-claude/compaction): tham khảo khả năng provider; không giả định DeepSeek/compatible có cùng API.
- [Anthropic prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching): động cơ giữ prefix ổn định; cache không thay thế kiểm tra đúng context.

Fan-in ba, pin/observed protocol, multi-range frontier, schema V3 và các con số cấu hình trong bản này là đề xuất thiết kế cho Atlas, không phải kết quả benchmark từ các nguồn trên.

## 22. Xác minh triển khai ngày 28/11/2026

- Rust core: 770 test pass; ba lỗi macOS đã có từ baseline vẫn còn: `scoped_synchronous_commands_are_visible_and_count_toward_manager_limits`, `quick_commands_complete_and_slow_commands_yield_with_incremental_output`, `rejects_a_non_unicode_automatic_workspace`.
- Native desktop: 82 test pass; frontend: 395 test pass. Cả hai bộ formatting và Clippy đều pass; frontend build và Tauri debug build không bundle thành công trên macOS.
- Đã review độc lập phần provider, quyền đọc lại, giao diện và tích hợp toàn bộ; các lỗi chặn đã có regression test và được sửa.
- Kiểm thử dùng provider giả và thư mục dữ liệu riêng. Fixture so sánh raw/masking/structured qua hai tầng merge kiểm tra giữ bằng chứng; chưa đo chất lượng ngôn ngữ, latency hay chi phí của model production.
- Chưa xác minh GUI thủ công hoặc hành vi native Windows. Auto vẫn là opt-in trong `[event_compaction]` của agent; giới hạn model chưa biết không được suy ra từ tên model.
