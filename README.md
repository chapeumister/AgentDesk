# AgentDesk

AgentDesk é um projeto AGPL-3.0 para assistência por agentes de IA em computadores Windows. O host oferece um diagnóstico local e uma sessão de leitura com aceite no computador assistido.

## Diagnóstico local

Execute o comando na raiz do projeto, em Windows com Rust MSVC 1.88 ou superior.

```powershell
cargo run --locked -p host -- --probe
```

O cartão mostra a versão do Windows, a sessão, os monitores e o resultado de dois testes fixos de shell. Um campo sai como `unknown` quando a informação é indisponível ou o teste passa do prazo. O cartão padrão omite nomes de usuário, títulos de janelas e listas de aplicativos.

Os comandos abaixo gravam a intenção antes do diagnóstico e verificam a cadeia depois.

```powershell
$log = Join-Path $env:LOCALAPPDATA ("agentdesk-probe-" + [guid]::NewGuid() + ".jsonl")
cargo run --locked -p host -- --probe --audit-log $log
cargo run --locked -p host -- --verify-log $log
```

Uma intenção sem resultado aparece em `unknown_outcome`. A biblioteca também permite comparar a cabeça da cadeia com uma cópia guardada separadamente para detectar a remoção de registros completos no fim do arquivo.

## Sessão de diagnóstico pelo MCP

1. Execute `npm --prefix relay ci` e inicie o relay com `npm --prefix relay run dev -- --local --ip 127.0.0.1 --port 8787`.
2. Compile com `cargo build --workspace --locked` e, em outro terminal, execute `.\target\debug\agentdesk-host.exe --serve-local --audit-log <arquivo.jsonl>`.
3. Aponte o cliente MCP para `target/debug/agentdesk-client.exe` usando stdio. A ferramenta `connect` recebe o convite que o host exibe.
4. Confirme no terminal do host digitando `ACEITAR`. O cliente pode chamar `probe` e receber o diagnóstico de leitura. Pressione Enter no host para encerrar a sessão.

O convite inclui um segredo aleatório descartável. O cliente e o host autenticam e cifram o canal ponta a ponta. O MCP registra suas ações separadamente no diretório `%LOCALAPPDATA%\AgentDesk\client-logs` por padrão. O host recebe o caminho do seu log pelo parâmetro `--audit-log`.

Para encerrar um convite ou uma sessão em caso de emergência, execute `agentdesk-host.exe --panic` em outro terminal no mesmo desktop Windows. O host fecha a conexão e registra o motivo no log da sessão.

### Conexão direta

Na mesma rede, inicie `agentdesk-host.exe --serve-direct <ip-do-host>:8788 --audit-log <arquivo.jsonl>` no computador assistido. Use o IP específico da interface de rede do host. Configure `agentdesk-client.exe --direct <ip-do-host>:8788` como servidor MCP no outro computador e passe o convite ao `connect`. O operador do host ainda precisa digitar `ACEITAR`. O host encerra a escuta depois de autenticar o convidado, e o diagnóstico trafega cifrado entre os dois programas.

Em redes diferentes, o cliente precisa conseguir alcançar o endereço e a porta do host. O modo direto aceita IPv4 e IPv6 e usa IPs numéricos. Para IPv6, coloque o endereço entre colchetes. O AgentDesk usa apenas o destino informado nesse modo e não altera o firewall ou o roteador.

### Relay externo

Com um relay do AgentDesk hospedado em um domínio WSS com certificado válido, execute o host com `--serve-remote wss://<domínio> --audit-log <arquivo.jsonl>` e o cliente MCP com `--remote-relay wss://<domínio>`. Os dois lados precisam usar o mesmo relay. O convite remoto usa um identificador aleatório de roteamento separado do segredo de autenticação apresentado ao cliente. O aceite, o encerramento local e o escopo de diagnóstico continuam no host.

O ambiente `pilot` publica o Worker separado `agentdesk-relay-pilot` no endereço `workers.dev` da conta Cloudflare e aceita somente convites do protocolo remoto. Rode `npx wrangler deploy --env pilot` no diretório `relay` usando uma conta autenticada. O endereço WSS é a URL retornada pelo deploy com `wss://` no lugar de `https://`.

Para testar o relay publicado com os processos de teste do host e do MCP, execute na raiz do projeto:

```powershell
$env:AGENTDESK_E2E_RELAY = 'wss://<domínio-do-piloto>'
cargo test --locked -p agentdesk-client --test e2e -- --ignored --test-threads=1
```

Para o teste entre computadores, abra o host em um terminal no PC assistido e use o cliente MCP no outro computador. Confira uma recusa com o primeiro convite. Em uma nova sessão, digite `ACEITAR` no host, solicite `probe` pelo cliente e encerre a sessão no host. Confirme que uma nova chamada ao diagnóstico falha e verifique a cadeia de auditoria do host com `--verify-log`. Use `--panic` em outro terminal do host para testar a revogação de emergência.

### Estrutura de uma janela selecionada

Para uma sessão local, execute `agentdesk-host.exe --windows` e escolha o identificador exibido ao lado da janela. Inicie o host com `--serve-window-local --window <id> --audit-log <arquivo.jsonl>`. O terminal mostra o aplicativo escolhido no momento do aceite. Depois de aceitar, mantenha a janela em primeiro plano.

O MCP pode pedir `probe` com `detail: "window_tree"`. A visão contém a estrutura de controles do aplicativo selecionado, com até três níveis. Campos de senha ficam sem rótulo. Uma mudança de janela, foco ou título exige retomar a janela original ou aprovar uma nova sessão.

Para compartilhar uma imagem da área interna da janela selecionada, inicie com `--serve-window-preview-local --window <id> --audit-log <arquivo.jsonl>`. A prévia aparece como permissão adicional no aceite. O MCP pode pedir `probe` com `detail: "window_preview"` e recebe uma imagem JPEG reduzida da janela quando ela permanece em primeiro plano.

### Visualizador local

Adicione `--viewer` à configuração do cliente MCP e abra o endereço que o cliente escreve no stderr. O visualizador mostra as sessões deste processo, as ações recentes e o último cartão de diagnóstico. A prévia autorizada aparece enquanto a sessão estiver ativa. O visualizador escuta em um endereço local aleatório e libera o conteúdo da sessão somente com o segredo do endereço exibido.

## Pacote Windows

Os instaladores e arquivos de código-fonte de cada versão estão na [página de lançamentos do AgentDesk](https://github.com/chapeumister/AgentDesk/releases).

No computador que vai receber o suporte, extraia o ZIP, dê dois cliques em `AgentDesk.exe` e escolha **Gerar convite**. Copie o convite para o operador e, quando aparecer o pedido no navegador, clique em **Permitir diagnóstico** para iniciar. Clique em **Encerrar sessão** para revogar o acesso. O painel é local e o diagnóstico exige seu aceite a cada sessão.

O pacote padrão funciona na mesma rede. Um pacote configurado com `-RelayUrl wss://seu-relay.example` também oferece conexão pela internet. Mantenha `agentdesk-relay.txt` na mesma pasta do aplicativo. O operador se conecta com `agentdesk-client.exe`, usando `--direct` para o endereço local ou `--remote-relay` para o endereço WSS que consta no convite.

Gere o pacote da versão compilada com `pwsh -NoProfile -File scripts/package-windows.ps1 -OutputZip .\AgentDesk-Windows.zip`. O ZIP inclui os executáveis de release, a licença, os scripts de instalação e remoção, os hashes SHA-256 e o registro de assinatura dos executáveis em `BUILD.json`.

Para instalar na pasta de programas do usuário, execute o script opcional `Install-AgentDesk.ps1` com PowerShell 7. O instalador confere os hashes. Use `Uninstall-AgentDesk.ps1` dentro da pasta instalada para remover os arquivos do produto.

## Testes

```powershell
cargo test --workspace --locked
npm --prefix relay ci
npm --prefix relay test
npm --prefix relay run typecheck
pwsh -NoProfile -File tests/e2e.ps1
```

O teste ponta a ponta usa o Worker local, um host Windows em processo de teste e o executável MCP por stdio. Ele verifica o aceite, a recusa, o diagnóstico, o escopo de ferramentas, o desligamento e os logs.
