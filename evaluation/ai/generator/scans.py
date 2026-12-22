"""The 36 pages of the set: 24 clean scans and 12 that are hard to read.

(name, language, style, typeface, labels a person would accept, the text exactly as it stands)
"""

SCANS = [
    ("scan-en-01-receipt.png", "en", "clean", "SansMono", ["receipt", "finance"], """GREENGATE HARDWARE
14 Mill Road

Hammer, 500 g        18.90
Nails, 60 mm          4.20
Wood glue             6.75
Total                29.85
Cash                 30.00
Change                0.15

12 March 2026  16:42"""),
    ("scan-en-02-notice.png", "en", "clean", "Sans", ["real-estate"], """NOTICE TO ALL RESIDENTS

The water will be turned off on
Wednesday, 6 May, from 9:00 to 13:00.
Please fill a jug the evening before
and keep all taps closed.

The caretaker"""),
    ("scan-en-03-letter.jpg", "en", "clean", "Serif", ["education"], """Dear parents,

The school trip to the farm is on 19 June.
The bus leaves at 8:15 and is back by 15:30.
Please pack a lunch, rain clothes and boots.
The trip costs 7.50 per child.

Kind regards,
Ms Abbott, class 3b"""),
    ("scan-en-04-invoice.png", "en", "clean", "Sans", ["invoice", "finance"], """INVOICE 3071

Window cleaning, 24 windows    96.00
Balcony doors, 2               14.00
Travel                          8.00
Total                         118.00

Due by 15 April 2026
Clearview Cleaning, Dover"""),
    ("scan-en-05-prescription.jpg", "en", "clean", "Serif", ["health"], """Dr L. Hartmann, eye specialist

Drops for dry eyes
One drop in each eye, four times a day
Use for six weeks
Do not wear contact lenses for
15 minutes after each use

Next visit: 3 August, 11:40"""),
    ("scan-en-06-contract.png", "en", "clean", "Serif", ["contract", "legal"], """LOAN OF A PICTURE

The owner lends the gallery one painting,
"Boats at Low Tide", from 1 May to
30 September 2026. The gallery insures it
for 12,000 and pays for the transport.
The painting may not be cleaned, reframed
or lent to anyone else.

Signed in two copies."""),
    ("scan-en-07-menu.webp", "en", "clean", "Serif", ["marketing"], """THE COPPER POT
Lunch, Monday to Friday

Pea soup with mint             5.50
Fish pie                      11.00
Baked aubergine                9.50
Apple crumble                  4.80

Please ask us about allergies."""),
    ("scan-en-08-minutes.png", "en", "clean", "Sans", ["meeting"], """Choir committee, 10 January 2026

1. Spring concert on 25 April. Hall booked.
2. Twelve new folders ordered, 54.00.
3. The piano needs tuning before Easter.
4. Karin takes over the mailing list.

Next meeting: 7 February"""),
    ("scan-en-09-label.gif", "en", "clean", "Sans-Bold", ["logistics"], """FRAGILE
THIS SIDE UP

Order 60-1147
2 of 5 boxes
Gross weight 17.4 kg
Keep dry"""),
    ("scan-en-10-certificate.png", "en", "clean", "Serif", ["education"], """CERTIFICATE

This is to certify that
Joanna Whitlock
has completed the course
First Aid at Work
on 28 February 2026
with 16 hours of training.

Valid for three years."""),
    ("scan-en-11-meter.jpg", "en", "clean", "SansMono", ["finance"], """ELECTRICITY METER READING

Meter number     4410 8826
Old reading      018204
New reading      019877
Used             1673 kWh
Period           1 Jan to 30 Jun 2026"""),
    ("scan-en-12-memo.png", "en", "clean", "Sans", ["hr", "security"], """To: all staff
Subject: new door codes

The code of the side door changes on
the first Monday of every month.
Ask for it at the front desk in person.
It is never sent by e-mail or telephone."""),
    ("scan-pt-01-recibo.png", "pt", "clean", "SansMono", ["receipt", "finance"], """PADARIA ESTRELA
Rua das Acácias, 81

6 pães de queijo     21,00
1 bolo de cenoura    28,50
2 cafés              11,00
Total             R$ 60,50

Pago com cartão
22/05/2026  08:14"""),
    ("scan-pt-02-aviso.png", "pt", "clean", "Sans", ["real-estate"], """AVISO AOS MORADORES

A manutenção do elevador será feita
na quinta-feira, 11 de junho,
das 8h00 às 12h00.
Pedimos desculpa pelo incômodo.

A administração"""),
    ("scan-pt-03-bilhete.jpg", "pt", "clean", "Serif", ["education"], """Senhores pais,

A reunião da turma será no dia 4 de março,
às 18h30, na sala 12.
Vamos falar sobre as leituras do trimestre
e sobre a visita ao planetário.

Contamos com a vossa presença.
Professora Lúcia"""),
    ("scan-pt-04-fatura.png", "pt", "clean", "Sans", ["invoice", "finance"], """FATURA 0092/2026

Conserto de máquina de lavar    85,00
Correia nova                    22,40
Deslocação                      15,00
Total                          122,40 EUR

Pagar até 30 de abril
Assistência Rápida, Braga"""),
    ("scan-pt-05-receita-medica.jpg", "pt", "clean", "Serif", ["health"], """Clínica São Bento
Dra. Regina Falcão

Pomada para a pele, 30 g
Aplicar uma camada fina, à noite,
durante 14 dias.
Evitar o sol nas mãos.

Voltar em 20 de julho, às 9h15."""),
    ("scan-pt-06-declaracao.png", "pt", "clean", "Serif", ["legal"], """DECLARAÇÃO

Declaro, para os devidos fins, que
Rui Manuel Seixas reside na
Travessa do Poço, n.º 9, desde
o dia 2 de janeiro de 2019.

Junta de Freguesia, 14 de abril de 2026"""),
    ("scan-pt-07-ementa.webp", "pt", "clean", "Serif", ["marketing"], """TASCA DO CAIS
Pratos do dia

Caldo verde                    3,20
Sardinhas assadas             10,50
Arroz de legumes               8,00
Pudim de ovos                  3,90

O pão e as azeitonas são oferta da casa."""),
    ("scan-pt-08-ata.png", "pt", "clean", "Sans", ["meeting"], """Reunião do clube de leitura, 3 de fevereiro

1. Livro de março: contos de autores do norte.
2. Encontros passam para as 19h30.
3. A biblioteca empresta dez exemplares.
4. O Paulo traz o café.

Próxima reunião: 3 de março"""),
    ("scan-pt-09-etiqueta.gif", "pt", "clean", "Sans-Bold", ["logistics"], """CUIDADO: VIDRO
NÃO EMPILHAR

Pedido 7-2093
Volume 1 de 3
Peso bruto 9,8 kg
Entregar na portaria"""),
    ("scan-pt-10-certificado.png", "pt", "clean", "Serif", ["education"], """CERTIFICADO

Certificamos que
Joaquim Prado Lemos
concluiu o curso de
Eletricidade Residencial
com carga horária de 80 horas,
em 27 de junho de 2026."""),
    ("scan-pt-11-ponto.jpg", "pt", "clean", "SansMono", ["hr"], """FOLHA DE PONTO: SEMANA 23

Segunda    08:02   17:05
Terça      07:58   17:00
Quarta     08:10   17:22
Quinta     FERIADO
Sexta      08:00   16:30"""),
    ("scan-pt-12-circular.png", "pt", "clean", "Sans", ["hr"], """Para: todos os colaboradores
Assunto: estacionamento

A partir de 1 de setembro, os lugares
1 a 6 são para visitantes.
Quem vem de bicicleta pode usar
o telheiro novo, junto ao portão."""),
    ("hard-en-01-receipt.jpg", "en", "tilted", "SansMono", ["receipt", "finance"], """CORNER BOOKS

Atlas of rivers      24.00
Notebook, A5          3.95
Pencils, 12           5.10
Total                33.05

Exchange within 14 days"""),
    ("hard-en-02-note.jpg", "en", "photographed", "Serif", ["personal"], """Gone to the market.
Soup is on the stove, turn it off at noon.
The plumber comes at 14:30,
the key is with Mrs Bell.
Back by five."""),
    ("hard-en-03-form.png", "en", "faded", "Sans", ["logistics"], """RETURN FORM

Order number: 48-2210
Item: rain jacket, size M
Reason: zip does not close
Wanted: replacement
Received on: 9 April 2026"""),
    ("hard-en-04-timetable.jpg", "en", "blurred", "SansMono", ["travel"], """FERRY, SUMMER 2026

Harbour   07:10  11:40  17:20
Island    08:05  12:35  18:15

No service on 21 June."""),
    ("hard-en-05-letter.png", "en", "faded", "Serif", ["finance", "legal"], """Second reminder

Our invoice 1180 of 4 February is still open.
Please pay 212.60 by 20 March 2026.
If your payment is already on its way,
thank you, and please ignore this letter."""),
    ("hard-en-06-warning.jpg", "en", "photographed", "Sans-Bold", ["security"], """DANGER
HIGH VOLTAGE
Do not open this door.
In an emergency call
the control room: 5520"""),
    ("hard-pt-01-recibo.jpg", "pt", "tilted", "SansMono", ["receipt", "finance"], """FARMÁCIA CENTRAL

Pensos rápidos       2,85
Termómetro          11,90
Creme de mãos        4,60
Total               19,35

Obrigado e volte sempre"""),
    ("hard-pt-02-bilhete.jpg", "pt", "photographed", "Serif", ["personal"], """Mãe, fui à casa do João.
Já dei comida ao gato.
O bolo está no forno até às 16h10,
não deixes queimar!
Volto antes do jantar."""),
    ("hard-pt-03-requisicao.png", "pt", "faded", "Sans", ["logistics"], """REQUISIÇÃO DE MATERIAL

Setor: manutenção
12 lâmpadas de 9 W
4 torneiras de cozinha
1 escada de 7 degraus
Urgente: não"""),
    ("hard-pt-04-horario.jpg", "pt", "blurred", "SansMono", ["travel"], """AUTOCARRO 27, DIAS ÚTEIS

Estação   06:50  09:20  18:05
Praia     07:25  09:55  18:40

Não circula em agosto."""),
    ("hard-pt-05-carta.png", "pt", "faded", "Serif", ["finance"], """Segundo aviso

A mensalidade de maio, no valor de R$ 145,00,
ainda não foi paga.
Pedimos que regularize até 12 de junho.
Se já pagou, desconsidere esta carta."""),
    ("hard-pt-06-placa.jpg", "pt", "photographed", "Sans-Bold", ["security"], """ATENÇÃO
PISO ESCORREGADIO
Use o corrimão.
Em caso de acidente,
ligue para o ramal 304."""),
]
